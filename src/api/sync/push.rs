// `pushOperations` (`docs/contract/sync.md`, "pushOperations"): the operations a cashier device
// queued, stored once and acknowledged in order.
//
// The order of the checks follows the pull: the credential and the budget (`budget.rs`), the body,
// the `x-lumio-app` header, the epoch, then one transaction that locks the device, writes the
// contact, ingests the batch (`ingest.rs`) and writes what the batch says about the device. The
// lock on the device row keeps the batches of one device from overlapping, also across two
// processes during a deploy, where the in-memory budget does not reach.

use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State, http::HeaderMap, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, EntityTrait, QuerySelect, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, schema::ArrayBuilder},
};

use super::{
    budget::{MAX_OPERATIONS, PushSlot, QUARANTINE_RETRY_AFTER},
    canonical,
    change::{self, SyncEntityType},
    contact, ingest,
    instant::is_utc_instant,
    pull::{
        ClientApp, DEVICE_EPOCH_MAX_LEN, StaleEpoch, check_client_version, check_device_epoch,
        nullable_body,
    },
    staff_lock,
    state::SyncDeviceState,
};
use crate::{
    api::{
        devices::principal::push_closed,
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge, RateLimited,
            database_error, invalid_field, rate_limited, response_examples, response_type,
        },
        json::JsonBytes,
        refunds::RefundFlag,
        sales::SaleFlag,
        shifts::ShiftFlag,
        subscription::{self, utc_text},
    },
    client_version::{ClientVersion, MinVersions},
    db::{Database, TenantTx, entity::device},
};

/// The kind of an operation, which says which payload field is filled. An operation of any other type is quarantined with `E-200002`.
///
/// - `sale.create`: the device took a paid sale.
/// - `staff_lock.report`: a staff PIN profile was locked on the device.
/// - `shift.open`: the device opened a shift.
/// - `shift.close`: the device closed a shift.
/// - `cash_movement.create`: cash was put in or taken out of the drawer of a shift.
/// - `refund.create`: the device paid back part or all of a sale. A till sends it for every refund it made, with the refund id it made, and it is never refused for a business rule.
#[derive(Clone, Copy, ToSchema)]
#[schema(examples("staff_lock.report"))]
pub(in crate::api) enum SyncOperationType {
    #[schema(rename = "sale.create")]
    SaleCreate,
    #[schema(rename = "staff_lock.report")]
    StaffLockReport,
    #[schema(rename = "shift.open")]
    ShiftOpen,
    #[schema(rename = "shift.close")]
    ShiftClose,
    #[schema(rename = "cash_movement.create")]
    CashMovementCreate,
    #[schema(rename = "refund.create")]
    RefundCreate,
}

impl SyncOperationType {
    pub(super) fn parse(text: &str) -> Option<Self> {
        match text {
            "sale.create" => Some(Self::SaleCreate),
            "staff_lock.report" => Some(Self::StaffLockReport),
            "shift.open" => Some(Self::ShiftOpen),
            "shift.close" => Some(Self::ShiftClose),
            "cash_movement.create" => Some(Self::CashMovementCreate),
            "refund.create" => Some(Self::RefundCreate),
            _ => None,
        }
    }
}

/// One operation of the outbox of a device. Every operation type has the same fields, and only the payload field of its `type` is filled. The server reads `type`, `version`, `createdAt` and the payload leniently, so an operation it cannot read is quarantined and does not fail the request.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncOperation {
    /// Operation id made on the device, any valid UUID. An id is applied once in a tenant.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    pub(super) id: String,
    /// The `deviceEpoch` the operation was created under, as the enrolment issued it. It never changes, also when the operation is pushed under a later epoch. The server books the operation to the outlet of that enrolment. An epoch that is no enrolment of this device is quarantined with `E-200003` and not acknowledged.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 64,
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30")
    )]
    pub(super) created_epoch: String,
    /// Counter per device and `createdEpoch`, from 1, without a gap, assigned when the operation is queued and never reused.
    #[schema(required = true, format = Int64, minimum = 1, examples(7))]
    pub(super) sequence: i64,
    #[serde(rename = "type", default)]
    #[schema(required = true, value_type = SyncOperationType, inline)]
    pub(super) op_type: Value,
    /// Version of the payload. The only version is 1.
    #[serde(default)]
    #[schema(required = true, value_type = i32, format = Int32, minimum = 1, examples(1))]
    pub(super) version: Value,
    /// The device clock when the operation was queued. Informational: the server never orders by it.
    #[serde(default)]
    #[schema(required = true, value_type = String, format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    pub(super) created_at: Value,
    #[serde(default)]
    #[schema(schema_with = sale_create_body)]
    pub(super) sale_create: Value,
    #[serde(default)]
    #[schema(schema_with = staff_lock_report_body)]
    pub(super) staff_lock_report: Value,
    #[serde(default)]
    #[schema(schema_with = shift_open_body)]
    pub(super) shift_open: Value,
    #[serde(default)]
    #[schema(schema_with = shift_close_body)]
    pub(super) shift_close: Value,
    #[serde(default)]
    #[schema(schema_with = cash_movement_create_body)]
    pub(super) cash_movement_create: Value,
    #[serde(default)]
    #[schema(schema_with = refund_create_body)]
    pub(super) refund_create: Value,
}

fn operations_schema() -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name("SyncOperation"))
        .max_items(Some(MAX_OPERATIONS))
        .description(Some(
            "The operations of the outbox, oldest enrolment first and then in ascending `sequence`. An empty list is a contact ping, and, after an answer with `status` `revoked`, the confirmation of a revoked device that its outbox is empty.",
        ))
        .examples([json!([])])
        .into()
}

fn sale_create_body() -> Schema {
    nullable_body(
        "SaleCreatePayload",
        "Filled when `type` is `sale.create`, else null.",
    )
}

fn staff_lock_report_body() -> Schema {
    nullable_body(
        "StaffLockReportPayload",
        "Filled when `type` is `staff_lock.report`, else null.",
    )
}

fn shift_open_body() -> Schema {
    nullable_body(
        "ShiftOpenPayload",
        "Filled when `type` is `shift.open`, else null.",
    )
}

fn shift_close_body() -> Schema {
    nullable_body(
        "ShiftClosePayload",
        "Filled when `type` is `shift.close`, else null.",
    )
}

fn cash_movement_create_body() -> Schema {
    nullable_body(
        "CashMovementCreatePayload",
        "Filled when `type` is `cash_movement.create`, else null.",
    )
}

fn refund_create_body() -> Schema {
    nullable_body(
        "RefundCreatePayload",
        "Filled when `type` is `refund.create`, else null.",
    )
}

/// Request body of `pushOperations`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncPushRequest {
    /// The enrolment the device holds, as `enrolDevice` returned it in `deviceEpoch`. A value that is not the current enrolment answers 409 `E-200001`.
    #[schema(
        min_length = 1,
        max_length = 64,
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30")
    )]
    device_epoch: String,
    /// The version of the app, such as `1.4.2`: 1 to 4 numbers of up to 9 digits, separated by dots.
    #[schema(min_length = 1, max_length = 39, examples("1.4.2"))]
    client_version: String,
    #[schema(schema_with = operations_schema)]
    operations: Vec<Value>,
    /// How many operations stay in the outbox after this request, plus the stock records that wait in the same queue. A stock record that was refused is not one of them, and neither is a count that waits for it. 0 means that nothing waits to be sent.
    #[schema(format = Int32, minimum = 0, examples(0))]
    pending_operation_count: i32,
}

/// What happened to one operation.
///
/// - `applied`: stored now. A problem the server found in a sale, a refund or a shift operation is in `flags`, and the status stays `applied`.
/// - `duplicate`: stored by an earlier push, nothing changed.
/// - `quarantined`: the server cannot read the operation, or already holds its id or sequence with other content. It is kept aside and its sequence is acknowledged. The device parks it and does not send it again unless a pull answers `reset` true.
/// - `not_processed`: skipped because an earlier sequence is missing, because the sales and refunds before it used up the stock movement budget of the request, or because the server cannot read it, or something before it, and the quarantine of the tenant is full for now. The device keeps it and sends it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("applied"))]
pub(in crate::api) enum SyncOperationStatus {
    Applied,
    Duplicate,
    Quarantined,
    NotProcessed,
}

/// Why an operation was not applied. It is block `20` of the error codes, with no HTTP status of its own, because it is the answer for one operation and not for the request.
///
/// - `E-200002`: the type or the version of the operation is not supported.
/// - `E-200003`: the payload is missing, is not valid for the type, or fills another payload field than the type says, or the `createdEpoch` is no enrolment of this device.
/// - `E-200004`: the id of the operation is already applied under another sequence, or its sequence already holds an operation with other content, as a cloned or restored device sends. Also when the server holds the sale, refund, shift or movement that it names with other values.
/// - `E-200005`: the operation was not processed because an earlier sequence is missing, because the sales and refunds before it in the request used up its budget of stock movements, or because the quarantine of the tenant is full for now. The device sends it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, ToSchema)]
#[schema(examples("E-200004"))]
pub(in crate::api) enum SyncOperationErrorCode {
    #[serde(rename = "E-200002")]
    UnsupportedOperation,
    #[serde(rename = "E-200003")]
    InvalidPayload,
    #[serde(rename = "E-200004")]
    ContentClash,
    // Also the answer for an operation that waits for a later request because the movement budget or
    // the quarantine budget is used up, so the name says only the first of its causes.
    #[serde(rename = "E-200005")]
    SequenceGap,
}

impl SyncOperationErrorCode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedOperation => "E-200002",
            Self::InvalidPayload => "E-200003",
            Self::ContentClash => "E-200004",
            Self::SequenceGap => "E-200005",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        [
            Self::UnsupportedOperation,
            Self::InvalidPayload,
            Self::ContentClash,
            Self::SequenceGap,
        ]
        .into_iter()
        .find(|code| code.as_str() == text)
    }

    fn message(self) -> &'static str {
        match self {
            Self::UnsupportedOperation => {
                "The type or the version of the operation is not supported."
            }
            Self::InvalidPayload => {
                "The operation is not valid for its type, or its createdEpoch is not an enrolment of this device."
            }
            Self::ContentClash => {
                "The id or the sequence of the operation is already held with other content."
            }
            Self::SequenceGap => {
                "An earlier sequence is missing, so the operation was not processed. Send it again once the gap is filled."
            }
        }
    }
}

/// One reason an operation was not applied.
#[derive(Serialize, ToSchema)]
pub(in crate::api) struct SyncOperationError {
    /// Dot path of the part of the operation the reason is about, such as `staffLockReport.failedAttempts`, or `_root` when it is about the operation as a whole.
    #[schema(min_length = 1, examples("_root"))]
    field: String,
    #[schema(inline)]
    code: SyncOperationErrorCode,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(
        min_length = 1,
        examples(
            "An earlier sequence is missing, so the operation was not processed. Send it again once the gap is filled."
        )
    )]
    message: &'static str,
}

// The field of a reason that is about the operation as a whole.
const ROOT_FIELD: &str = "_root";

/// The reason the server refused to apply an operation as it is, before it becomes the result.
#[derive(Clone)]
pub(super) struct Refusal {
    pub(super) code: SyncOperationErrorCode,
    pub(super) field: String,
    // The SQLSTATE, when the database refused the operation.
    pub(super) sqlstate: Option<String>,
}

impl Refusal {
    pub(super) fn new(code: SyncOperationErrorCode, field: String) -> Self {
        Self {
            code,
            field,
            sqlstate: None,
        }
    }

    pub(super) fn root(code: SyncOperationErrorCode) -> Self {
        Self::new(code, ROOT_FIELD.to_owned())
    }

    /// The path of the part that is wrong, none when it is the operation as a whole.
    pub(super) fn path(&self) -> Option<&str> {
        Some(self.field.as_str()).filter(|field| *field != ROOT_FIELD)
    }

    pub(super) fn into_error(self) -> SyncOperationError {
        SyncOperationError {
            field: self.field,
            code: self.code,
            message: self.code.message(),
        }
    }
}

/// A problem the server found in a sale, a refund or a shift operation, accepted and flagged. A sale can raise `unknown_reference`, `receipt_number_reused`, `totals_mismatch`, `staff_lacked_permission` and `clock_out_of_range`. A refund can raise `quantity_exceeded`, `unknown_reference`, `totals_mismatch`, `staff_lacked_permission` and `clock_out_of_range`, and `ops_after_close` when only its cash counts. A shift operation can raise `second_open_on_device`, `ops_after_close`, `staff_lacked_permission`, `clock_out_of_range`, `unknown_reference` and `value_out_of_range`.
///
/// - `second_open_on_device`: a shift was opened while another shift of the same till was still open.
/// - `ops_after_close`: a close, a cash movement, a sale or a refund arrived for a shift that was already closed. A sale or a stored refund that causes it does not list it in its own result, and it shows on the shift only.
/// - `staff_lacked_permission`: the role of the staff member lacks a permission the operation needed. The role is the one the staff member holds when the server receives it, so a role changed since can cause the flag.
/// - `clock_out_of_range`: the time the till gave is more than 5 minutes after the server received the operation, or more than 7 days before.
/// - `unknown_reference`: the operation names a staff member, a shift, an item or a tender that the server does not know, or a shift of another till. A refund with this flag is sent again once a day as a new operation with the same refund id, because the server may not have stored it.
/// - `value_out_of_range`: an amount or a note of a shift operation is outside what a till is meant to send. The value is kept as sent. A cash record with a `reason` the server does not know gets it too, and the reason is stored as null.
/// - `receipt_number_reused`: another sale of the same till has the receipt number already.
/// - `totals_mismatch`: the amounts of a sale do not add up, or the sale is so large that the stock it takes out, or the cost of a line, is more than the records can hold, and then it takes no stock out and has no costs. For a refund, an amount is more than 1 rupiah from the amount that `createRefund` works out, or the stock is more than the records can hold, and then it moves no stock.
/// - `quantity_exceeded`: a refund took back more units than were left on a line. The money counts in full, and the units, the tax, the cost and the stock only once.
// One enum for all kinds of operation on purpose: the generator of the Kotlin clients cannot read
// a union of two schemas, and the values that two kinds share are spelled the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("totals_mismatch"))]
pub(in crate::api) enum SyncOperationFlag {
    SecondOpenOnDevice,
    OpsAfterClose,
    StaffLackedPermission,
    ClockOutOfRange,
    UnknownReference,
    ValueOutOfRange,
    ReceiptNumberReused,
    TotalsMismatch,
    QuantityExceeded,
}

impl From<ShiftFlag> for SyncOperationFlag {
    fn from(flag: ShiftFlag) -> Self {
        match flag {
            ShiftFlag::SecondOpenOnDevice => Self::SecondOpenOnDevice,
            ShiftFlag::OpsAfterClose => Self::OpsAfterClose,
            ShiftFlag::StaffLackedPermission => Self::StaffLackedPermission,
            ShiftFlag::ClockOutOfRange => Self::ClockOutOfRange,
            ShiftFlag::UnknownReference => Self::UnknownReference,
            ShiftFlag::ValueOutOfRange => Self::ValueOutOfRange,
        }
    }
}

impl From<SaleFlag> for SyncOperationFlag {
    fn from(flag: SaleFlag) -> Self {
        match flag {
            SaleFlag::UnknownReference => Self::UnknownReference,
            SaleFlag::ReceiptNumberReused => Self::ReceiptNumberReused,
            SaleFlag::TotalsMismatch => Self::TotalsMismatch,
            SaleFlag::StaffLackedPermission => Self::StaffLackedPermission,
            SaleFlag::ClockOutOfRange => Self::ClockOutOfRange,
        }
    }
}

impl From<RefundFlag> for SyncOperationFlag {
    fn from(flag: RefundFlag) -> Self {
        match flag {
            RefundFlag::ClockOutOfRange => Self::ClockOutOfRange,
            RefundFlag::QuantityExceeded => Self::QuantityExceeded,
            RefundFlag::StaffLackedPermission => Self::StaffLackedPermission,
            RefundFlag::TotalsMismatch => Self::TotalsMismatch,
            RefundFlag::UnknownReference => Self::UnknownReference,
        }
    }
}

/// The outcome of one operation of the request.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncOperationResult {
    /// The `id` of the operation.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// The `sequence` of the operation.
    #[schema(format = Int64, minimum = 1, examples(7))]
    sequence: i64,
    #[schema(inline)]
    pub(super) status: SyncOperationStatus,
    #[schema(schema_with = errors_schema)]
    errors: Vec<SyncOperationError>,
    #[schema(schema_with = flags_schema)]
    flags: Vec<SyncOperationFlag>,
}

fn flags_schema() -> Schema {
    array_result(
        "SyncOperationFlag",
        "What the server found odd about this operation and flagged on the sale, the refund or the shift: a sale, a refund or a shift operation can set some, and the status stays `applied`. It lists what this operation raised, also when the shift had the flag already. A sale and a stored refund list only the flags they raised on the sale or the refund: the `ops_after_close` they cause shows on the shift and not in their result. A refund of which only the cash counts lists what it raised on the shift. Empty for every other operation, for an operation that changed nothing, except a `refund.create` that the server still cannot store, and for a `duplicate`, a `quarantined` and a `not_processed` result.",
        json!([]),
    )
}

fn errors_schema() -> Schema {
    array_result(
        "SyncOperationError",
        "Why the operation was not applied. Empty unless the status is `quarantined` or `not_processed`. A replay of a quarantined operation lists the reason it was quarantined for.",
        json!([]),
    )
}

impl SyncOperationResult {
    pub(super) fn new(
        id: Uuid,
        sequence: i64,
        status: SyncOperationStatus,
        refusal: Option<Refusal>,
    ) -> Self {
        Self {
            id: id.to_string(),
            sequence,
            status,
            errors: refusal.into_iter().map(Refusal::into_error).collect(),
            flags: Vec::new(),
        }
    }

    pub(super) fn applied(id: Uuid, sequence: i64, flags: Vec<SyncOperationFlag>) -> Self {
        Self {
            flags,
            ..Self::new(id, sequence, SyncOperationStatus::Applied, None)
        }
    }
}

/// What the server holds after a push: one result per operation, the acknowledged sequence and the state the device must obey.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncPushResult {
    #[schema(schema_with = results_schema)]
    results: Vec<SyncOperationResult>,
    /// The highest sequence the server holds as processed (applied, duplicate or quarantined) for the `createdEpoch` of the last operation of the request, or for `deviceEpoch` when the request has no operation.
    #[schema(format = Int64, minimum = 0, examples(7))]
    last_acked_sequence: i64,
    /// The server clock when the answer was made. The till counts on from it for every time it sends, `soldAt` and the `occurredAt` of a stock record included.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    server_time: String,
    #[schema(schema_with = device_state)]
    device_state: SyncDeviceState,
}

fn results_schema() -> Schema {
    array_result(
        "SyncOperationResult",
        "One result per operation of the request, in the same order.",
        json!([]),
    )
}

fn device_state() -> Schema {
    object_result(
        "SyncDeviceState",
        "The state the device must obey: its status, the subscription, whether it may sell, when it locks and whether the app must be updated.",
        super::pull::device_state_example(),
    )
}

success_body!(
    pub(in crate::api) SyncPushBody,
    "Body of a successful response that returns the results of a push.",
    SyncPushResult,
    object_result(
        "SyncPushResult",
        "The result of each operation, the acknowledged sequence and the state of the device.",
        json!({
            "results": [{
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
                "sequence": 7,
                "status": "applied",
                "errors": [],
                "flags": [],
            }],
            "lastAckedSequence": 7,
            "serverTime": "2026-12-20T09:00:00.000Z",
            "deviceState": super::pull::device_state_example(),
        })
    )
);

response_examples!(
    PushRefused,
    "The body is not valid JSON, does not match the schema, or breaks a rule of the request or of the envelope of one operation (`E-100005`, which names the field), or the `x-lumio-app` header is missing or not one of the two values (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidApp",
            "The `x-lumio-app` header is refused.",
            ApiError::InvalidQuery
        ),
    ]
);

response_type!(
    PushDeviceRevoked,
    ApiError::DeviceRevoked,
    "The device is revoked and its push window is over: it confirmed an empty outbox, or 7 days passed since the revoke (`E-170005`)."
);

#[utoipa::path(
    post,
    path = "/sync/push",
    operation_id = "pushOperations",
    tag = crate::api::SYNC_TAG,
    summary = "Push the queued operations of the device",
    description = "Stores the operations a till queued and returns one result per operation. An operation is known by its `id` and by its `sequence` in the `createdEpoch` it was made under, so a retry, a replay and a lost response change nothing: an operation the server already holds answers `duplicate`. The server takes the operations of one `createdEpoch` in `sequence` order and expects the sequence after the highest it acknowledged. An operation at a gap and every later operation of the request answer `not_processed` with `E-200005`, and nothing of them is stored. The sales and refunds of one request write at most 20,000 stock movements: the first one that would pass that and every later operation answer the same way, and a sale or a refund is stored whatever it writes when nothing earlier in the request wrote a movement. An operation the server cannot read, or whose `id` or `sequence` it already holds with other content, answers `quarantined`. It is kept aside and its sequence is acknowledged. One tenant can have at most 64 MiB of operations kept aside in 24 hours. Past that, an operation that would be kept aside and every later one answer `not_processed` with `E-200005`, and when it is the first operation of the request the answer is 429 `E-100007` with a `Retry-After` of 15 minutes. Nothing is stored and no sequence is used up, so the device keeps its operations and sends them again after the wait. The device keeps an operation for 14 days after an `applied` or `duplicate` answer, and a quarantined one at least as long. It does not send these again, except when a pull answers `reset` true, which can follow a database restore: then it sends again every operation it still keeps that it made under its current `deviceId`, unchanged and in order, and its stock records with them. When an app update can send a parked `E-200002` or `E-200003` op correctly, the till queues it as a new op with a new `id`, the same `createdEpoch` with the next `sequence` of that epoch, and the same sale, shift, movement or refund id. Not so for `E-200003` on `createdEpoch`. A `refund.create` is never refused for a business rule, because the customer has the money: the cash of a refund that the server cannot store still leaves the shift, and the result has `unknown_reference`. The till then queues the refund again once a day as a new op, with the same refund id and values, until an `applied` answer has no `unknown_reference` or the 14 days end. A `duplicate` does not end it, because it has no flags. Store the JSON of an operation when it is queued and resend it unchanged, because a `null` in place of an absent field inside the payload is other content. `lastAckedSequence` is the highest acknowledged sequence of the `createdEpoch` of the last operation. When `pendingOperationCount` is 0 and no operation is `not_processed`, the server records the time as the last sync of the device. The server also keeps `pendingOperationCount`, plus one for each `not_processed` operation, as the number of operations and stock records the device has not sent yet, so that a stock count can warn when a till still holds sales. The `deviceState.status` of a revoked device is `revoked`. It pushes until it confirms that its outbox is empty, or for 7 days after the revoke. It confirms with an empty `operations` and `pendingOperationCount` 0, sent after an answer with `status` `revoked` to an earlier call that left nothing unsent. So from the first answer with `status` `revoked` the till stops the timer ping and sends an empty batch only when it has no open shift and is ready to wipe. After the confirmation, or those 7 days, it gets 403 `E-170005`, also with an access token that has not expired. A call that gets 200 is contact, and so is a 429 unless the same device has a push running, which leaves the contact to that push: the server writes `lastContactAt` of the device at most once a minute. The call works when the tenant is `read_only` and when the device is locked. A `deviceEpoch` that is not the current enrolment gets 409 `E-200001`, and nothing is written. The `x-lumio-app` header says which app calls, which decides `minClientVersion`. A device has one push at a time, and a second one gets 429 `E-100007` with `Retry-After` at once. Only the first call with a new access token waits for the push that is running, for at most 5 seconds. 2 bodies are parsed at once in all. A push whose body is read waits up to 5 seconds, in the order the pushes came, for one of those 2 places, so its answer can come 5 seconds after the batch alone would take, and a client sets a read timeout of at least 30 seconds for this call. A push that timed out on the client is safe to resend. It gets 429 `E-100007` with `Retry-After` at once when its body does not fit in the 8 MiB of bodies that may wait, and after the 5 seconds when no place came free. A body is at most 1 MiB with at most 50 operations. A batch is stored whole or not at all, so after a 500 or a 503 the device sends the same batch again.",
    params(("x-lumio-app" = ClientApp, Header, description = "The app that calls: `cashier-android` or `cashier-desktop`.", example = "cashier-android")),
    request_body(
        content = SyncPushRequest,
        description = "The enrolment, the app version, the operations and how many stay unsent.",
        example = json!({
            "deviceEpoch": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30",
            "clientVersion": "1.4.2",
            "operations": [{
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
                "createdEpoch": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30",
                "sequence": 7,
                "type": "staff_lock.report",
                "version": 1,
                "createdAt": "2026-12-20T09:00:00.000Z",
                "staffLockReport": {
                    "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f02",
                    "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
                    "event": "hard_lock",
                    "failedAttempts": 10,
                    "occurredAt": "2026-12-20T09:00:00.000Z",
                },
            }],
            "pendingOperationCount": 0,
        }),
    ),
    security(("device" = [])),
    responses(
        (status = OK, description = "One result per operation.", body = SyncPushBody),
        (status = BAD_REQUEST, response = inline(PushRefused)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PushDeviceRevoked)),
        (status = CONFLICT, response = inline(StaleEpoch)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn push_operations(
    State(database): State<Database>,
    State(min_versions): State<MinVersions>,
    slot: PushSlot,
    headers: HeaderMap,
    body: Result<JsonBytes, Response>,
) -> Result<Json<SyncPushBody>, Response> {
    let body = body?;
    // Held to the end, so at most the places of the budget parse a body or run a batch at once.
    let _permit = slot.ingest_permit(&database, body.len()).await?;
    let request: SyncPushRequest = body.parse()?;
    let checked = request.check()?;
    let app = ClientApp::from_headers(&headers)?;
    let session = &slot.session;
    // Compared as text on purpose, as in the pull.
    if checked.device_epoch != session.epoch.to_string() {
        return Err(ApiError::StaleDeviceEpoch.into());
    }

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let device = lock_device(&tx, session.device_id, session.epoch).await?;
    let last_contact_at = contact::record(&tx, session.device_id)
        .await
        .map_err(database_error)?
        .unwrap_or(device.last_contact_at);
    let ingested = ingest::run(
        &tx,
        session.device_id,
        device.revoked_at.is_some(),
        session.epoch,
        &checked.operations,
    )
    .await?;
    let not_processed: i32 = ingested
        .results
        .iter()
        .map(|result| i32::from(result.status == SyncOperationStatus::NotProcessed))
        .sum();
    // Nothing is left unsent when the device says so and no operation was skipped.
    let synced = checked.pending_operation_count == 0 && not_processed == 0;
    // A revoked device that sends nothing and holds nothing has handed over all it had, once an
    // earlier push since the revoke left nothing unsent and was answered `revoked`. Without that,
    // the first idle ping after the revoke would end it.
    let confirms_drain = device.revoked_at.is_some()
        && device.last_sync_at > device.revoked_at
        && checked.operations.is_empty()
        && synced;
    // The device counted its outbox before it saw the results, so an operation that was skipped
    // stays unsent and is added to what it said.
    let still_unsent = checked
        .pending_operation_count
        .saturating_add(not_processed);
    write_sync(&tx, session.device_id, synced, confirms_drain, still_unsent)
        .await
        .map_err(database_error)?;
    if ingested.quarantine_blocked {
        // Committed for the contact and the count of unsent operations. Nothing else was written.
        tx.commit().await.map_err(database_error)?;
        return Err(rate_limited(QUARANTINE_RETRY_AFTER));
    }
    let state = SyncDeviceState::new(
        device.revoked_at,
        last_contact_at,
        subscription::load_in(&tx).await?,
        &checked.client_version,
        app.minimum(&min_versions),
    );
    // Last, because a stamp holds the change counter of the tenant until the commit.
    staff_lock::stamp_locked(&tx, &ingested.locked_staff).await?;
    let refunds: Vec<_> = ingested
        .refunded_elsewhere
        .iter()
        .map(|&(id, outlet_id)| (SyncEntityType::SaleRefund, id, outlet_id))
        .collect();
    change::stamp_refunds(&tx, &refunds)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(SyncPushBody::new(
        SyncPushResult {
            results: ingested.results,
            last_acked_sequence: ingested.last_acked_sequence,
            server_time: utc_text(TimeDateTimeWithTimeZone::now_utc()),
            device_state: state,
        },
        Meta::default(),
    )))
}

// A request whose fields passed their rules.
struct Checked {
    device_epoch: String,
    client_version: ClientVersion,
    pending_operation_count: i32,
    operations: Vec<PushedOp>,
}

/// An operation whose envelope passed: the keys that say where it belongs, with the JSON as
/// received, which the hash and the quarantine need.
pub(super) struct PushedOp {
    pub(super) id: Uuid,
    pub(super) sequence: i64,
    // None when the text is no UUID, so the device has no enrolment of that name.
    pub(super) epoch: Option<Uuid>,
    pub(super) operation: SyncOperation,
    pub(super) raw: Value,
    // Of `raw`, read once for the replay check and the row that stores the operation.
    pub(super) hash: Vec<u8>,
}

impl SyncPushRequest {
    fn check(self) -> Result<Checked, Response> {
        check_device_epoch(&self.device_epoch)?;
        let client_version = check_client_version(&self.client_version)?;
        if self.pending_operation_count < 0 {
            return Err(invalid_field(
                "pendingOperationCount",
                "`pendingOperationCount` is 0 or more.".to_owned(),
            ));
        }
        if self.operations.len() > MAX_OPERATIONS {
            return Err(invalid_field(
                "operations",
                format!("`operations` holds at most {MAX_OPERATIONS} operations."),
            ));
        }
        Ok(Checked {
            device_epoch: self.device_epoch,
            client_version,
            pending_operation_count: self.pending_operation_count,
            operations: read_operations(self.operations)?,
        })
    }
}

// Only what keys an operation fails the request: a request with an operation that cannot be placed
// cannot say which sequence it is about. Anything else about an operation is read leniently and
// fails that operation alone, because a request that is refused whole would hold the outbox for good.
fn read_operations(raw: Vec<Value>) -> Result<Vec<PushedOp>, Response> {
    let mut ids = HashSet::new();
    let mut last_sequence: HashMap<String, i64> = HashMap::new();
    let mut operations = Vec::with_capacity(raw.len());
    for (position, raw) in raw.into_iter().enumerate() {
        let refuse = |field: &str, message: &str| {
            invalid_field(format!("operations.{position}{field}"), message.to_owned())
        };
        // A JSON array also deserialises into the fields of the struct, by position, and then has
        // no key for the hash or the payload to be read from.
        let object_only = || {
            refuse(
                "",
                "An operation is an object with `id`, `createdEpoch` and `sequence`.",
            )
        };
        if !raw.is_object() {
            return Err(object_only());
        }
        let operation = SyncOperation::deserialize(&raw).map_err(|_| object_only())?;
        let id = parse_uuid(&operation.id)
            .ok_or_else(|| refuse(".id", "`id` is a UUID in lowercase hyphenated form."))?;
        if !(1..=DEVICE_EPOCH_MAX_LEN).contains(&operation.created_epoch.chars().count())
            || operation.created_epoch.chars().any(char::is_control)
        {
            return Err(refuse(
                ".createdEpoch",
                "`createdEpoch` is 1 to 64 characters without control characters.",
            ));
        }
        if operation.sequence < 1 {
            return Err(refuse(".sequence", "`sequence` is 1 or more."));
        }
        if !ids.insert(id) {
            return Err(refuse(".id", "`id` is repeated in this request."));
        }
        // Keyed by the epoch as the ingest reads it, so two spellings of one epoch are one.
        let epoch = Uuid::parse_str(&operation.created_epoch).ok();
        let key = epoch.map_or_else(
            || operation.created_epoch.clone(),
            |epoch| epoch.to_string(),
        );
        let previous = last_sequence.insert(key, operation.sequence);
        if previous.is_some_and(|previous| operation.sequence <= previous) {
            return Err(refuse(
                ".sequence",
                "`sequence` ascends within one `createdEpoch`.",
            ));
        }
        operations.push(PushedOp {
            id,
            sequence: operation.sequence,
            epoch,
            operation,
            hash: canonical::payload_hash(&raw),
            raw,
        });
    }
    Ok(operations)
}

/// A UUID in the one form the contract writes, lowercase with hyphens, so the id a device gets back
/// is the text it sent.
pub(super) fn parse_uuid(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text)
        .ok()
        .filter(|uuid| uuid.to_string() == text)
}

// The checks every payload parser shares, so the refusals of all operation types read alike. The
// field of a refusal is the first that breaks a rule, in the order of the schema, written
// `<payload>.<field>`. A payload that is no object, or has a missing field or a field of the wrong
// type, is refused as a whole, under the name of the payload alone.
pub(super) struct Reader {
    payload: &'static str,
}

impl Reader {
    pub(super) fn new(payload: &'static str) -> Self {
        Self { payload }
    }

    pub(super) fn refuse(&self, field: Option<&str>) -> Refusal {
        Refusal::new(
            SyncOperationErrorCode::InvalidPayload,
            field.map_or_else(
                || self.payload.to_owned(),
                |field| format!("{}.{field}", self.payload),
            ),
        )
    }

    pub(super) fn read<T: DeserializeOwned>(&self, value: &Value) -> Result<T, Refusal> {
        // An array would also deserialise, by position, and is not the schema.
        if !value.is_object() {
            return Err(self.refuse(None));
        }
        T::deserialize(value).map_err(|_| self.refuse(None))
    }

    pub(super) fn uuid(&self, text: &str, field: &str) -> Result<Uuid, Refusal> {
        parse_uuid(text).ok_or_else(|| self.refuse(Some(field)))
    }

    pub(super) fn instant(&self, text: String, field: &str) -> Result<String, Refusal> {
        if is_utc_instant(&text) {
            Ok(text)
        } else {
            Err(self.refuse(Some(field)))
        }
    }
}

// The device row, locked until the commit, so two pushes of one device run one after the other.
// `NO KEY UPDATE` is what every other writer of the device takes (`FOR UPDATE` would also block the
// inserts that point at it). A push holds it while it locks a staff profile, and a manager who
// makes an enrolment code for a till or revokes it locks the profile and then the till, so the two
// can wait on each other. Two devices that send the same operation ids in opposite order (cloned
// outboxes) wait on each other at the unique index of the ids in the same way. The database ends
// one after a second, and a push that is ended is a 503, which the device answers by sending the
// same batch again. That retry is accepted.
async fn lock_device(
    tx: &TenantTx,
    device_id: Uuid,
    epoch: Uuid,
) -> Result<device::Model, Response> {
    let device = device::Entity::find_by_id((tx.tenant_id(), device_id))
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::NotSignedIn)?;
    // An enrolment that committed after the credential was read: the token belongs to the old one.
    if device.epoch != epoch {
        return Err(ApiError::NotSignedIn.into());
    }
    // A drain or a window that ended after the credential was read.
    if push_closed(
        device.revoked_at,
        device.drained_at,
        TimeDateTimeWithTimeZone::now_utc(),
    ) {
        return Err(ApiError::DeviceRevoked.into());
    }
    Ok(device)
}

// The one write of device state besides contact: when the device last synced and drained, and how
// many operations it still held. A push that leaves the unsent count as it was and sets neither
// `last_sync_at` nor `drained_at` writes nothing.
async fn write_sync(
    tx: &TenantTx,
    device_id: Uuid,
    synced: bool,
    drained: bool,
    still_unsent: i32,
) -> Result<(), sea_orm::DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "update device
         set last_pending_operation_count = $5,
             last_sync_at = case when $3 then now() else last_sync_at end,
             drained_at = case when $4 then now() else drained_at end
         where tenant_id = $1 and id = $2
           and ($3 or $4 or last_pending_operation_count <> $5)",
        [
            tx.tenant_id().into(),
            device_id.into(),
            synced.into(),
            drained.into(),
            still_unsent.into(),
        ],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::{
        super::{refund, sale, shift},
        *,
    };

    #[test]
    fn the_schema_states_the_limits_of_the_check() {
        let schema = serde_json::to_value(SyncPushRequest::schema()).unwrap();
        let property = |name: &str, key: &str| schema["properties"][name][key].clone();
        assert_eq!(property("deviceEpoch", "maxLength"), DEVICE_EPOCH_MAX_LEN);
        assert_eq!(
            property("clientVersion", "maxLength"),
            ClientVersion::MAX_LEN
        );
        let operation = serde_json::to_value(SyncOperation::schema()).unwrap();
        assert_eq!(
            operation["properties"]["createdEpoch"]["maxLength"],
            DEVICE_EPOCH_MAX_LEN
        );
    }

    #[test]
    fn the_operation_codes_are_not_codes_of_the_api() {
        let operation = serde_json::to_value(SyncOperationErrorCode::schema()).unwrap();
        let api = serde_json::to_value(ApiError::schema()).unwrap();
        let values = |schema: &Value| -> Vec<String> {
            schema["enum"]
                .as_array()
                .unwrap()
                .iter()
                .map(|code| code.as_str().unwrap().to_owned())
                .collect()
        };
        let own = values(&operation);
        assert_eq!(own.len(), 4);
        for code in &own {
            assert!(
                !values(&api).contains(code),
                "{code} is also a code of the API"
            );
            assert!(SyncOperationErrorCode::parse(code).is_some(), "{code}");
        }
        for code in [
            SyncOperationErrorCode::UnsupportedOperation,
            SyncOperationErrorCode::InvalidPayload,
            SyncOperationErrorCode::ContentClash,
            SyncOperationErrorCode::SequenceGap,
        ] {
            assert!(own.contains(&code.as_str().to_owned()));
            assert_eq!(serde_json::to_value(code).unwrap(), code.as_str());
        }
    }

    #[test]
    fn the_payload_field_of_the_schema_is_the_field_that_is_read() {
        let schema = serde_json::to_value(SyncOperation::schema()).unwrap();
        for field in [
            sale::FIELD,
            refund::FIELD,
            staff_lock::PAYLOAD_FIELD,
            shift::OPEN_FIELD,
            shift::CLOSE_FIELD,
            shift::MOVEMENT_FIELD,
        ] {
            assert!(schema["properties"][field].is_object(), "{field}");
        }
    }

    #[test]
    fn the_type_of_the_schema_is_the_type_that_is_read() {
        let schema = serde_json::to_value(SyncOperationType::schema()).unwrap();
        let types = [
            "sale.create",
            "staff_lock.report",
            "shift.open",
            "shift.close",
            "cash_movement.create",
            "refund.create",
        ];
        assert_eq!(schema["enum"], json!(types));
        for text in types {
            assert!(SyncOperationType::parse(text).is_some(), "{text}");
        }
        assert!(SyncOperationType::parse("refund.update").is_none());
    }

    #[test]
    fn a_flag_of_a_sale_a_refund_or_a_shift_is_written_as_its_own_name() {
        for flag in [
            ShiftFlag::SecondOpenOnDevice,
            ShiftFlag::OpsAfterClose,
            ShiftFlag::StaffLackedPermission,
            ShiftFlag::ClockOutOfRange,
            ShiftFlag::UnknownReference,
            ShiftFlag::ValueOutOfRange,
        ] {
            let written = serde_json::to_value(SyncOperationFlag::from(flag)).unwrap();
            assert_eq!(written, flag.name());
        }
        for flag in [
            SaleFlag::UnknownReference,
            SaleFlag::ReceiptNumberReused,
            SaleFlag::TotalsMismatch,
            SaleFlag::StaffLackedPermission,
            SaleFlag::ClockOutOfRange,
        ] {
            let written = serde_json::to_value(SyncOperationFlag::from(flag)).unwrap();
            assert_eq!(written, flag.name());
        }
        for flag in [
            RefundFlag::ClockOutOfRange,
            RefundFlag::QuantityExceeded,
            RefundFlag::StaffLackedPermission,
            RefundFlag::TotalsMismatch,
            RefundFlag::UnknownReference,
        ] {
            let written = serde_json::to_value(SyncOperationFlag::from(flag)).unwrap();
            assert_eq!(written, flag.name());
        }
        let schema = serde_json::to_value(SyncOperationFlag::schema()).unwrap();
        assert_eq!(schema["enum"].as_array().unwrap().len(), 9);
    }
}
