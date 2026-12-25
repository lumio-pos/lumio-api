// What a cashier device pulls, pushes and how it is kept in step (`docs/contract/sync.md`).

mod body;
pub(super) mod budget;
mod canonical;
pub(super) mod change;
mod contact;
mod cursor;
mod ingest;
pub(super) mod instant;
pub(super) mod pull;
pub(super) mod push;
mod refund;
mod sale;
pub(super) mod shift;
mod staff_lock;
mod state;

pub(super) use body::{
    DeviceIngredient, DeviceItem, DeviceModifier, DeviceModifierGroup, DeviceOutletConfig,
    DeviceSaleRefund, DeviceSaleRefundLine, DeviceStaffProfile, DeviceTender,
};
pub(super) use pull::{ClientApp, SyncPullChange, SyncPullResult};
pub(super) use push::{
    SyncOperation, SyncOperationError, SyncOperationErrorCode, SyncOperationFlag,
    SyncOperationResult, SyncOperationStatus, SyncOperationType, SyncPushResult,
};
pub(super) use refund::{RefundCreatePayload, RefundCreatePayloadLine};
pub(super) use sale::{
    SaleCreatePayload, SaleLine, SaleLineDiscount, SaleLineModifier, SaleTax, SaleTender,
    discounts_schema, modifiers_schema, taxes_schema, tenders_schema,
};
pub(super) use shift::{
    CashMovementCreatePayload, CashMovementPayloadKind, ShiftClosePayload, ShiftOpenPayload,
};
pub(super) use staff_lock::{StaffLockEvent, StaffLockReportPayload, stamp_locked};
pub(super) use state::SyncDeviceState;
