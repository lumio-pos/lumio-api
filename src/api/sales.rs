// The sales area (`docs/contract/sales-refunds.md`). Only the flag of a sale is here for now: the
// pushed sale sets it (`sync/sale.rs`), and the reads and the refunds that come with their own
// issues add to this file.

/// A fact about a sale that the server accepted and that the owner should look at.
///
/// - `unknown_reference`: the sale names an item, a tender, a staff member or a shift that the server does not know, or a shift of another till.
/// - `receipt_number_reused`: another sale of the same till has this receipt number already.
/// - `totals_mismatch`: the amounts of the sale do not add up. The server adds up what the till sent and never works out a price or a tax itself. It is also set when the stock the sale takes out is more than the stock records can hold, and then the sale takes no stock out.
/// - `staff_lacked_permission`: the role of the staff member lacks a permission the sale needed, such as selling or giving a manual discount.
/// - `clock_out_of_range`: the time the till gave for the sale is more than 5 minutes after the server received it, or more than 7 days before.
// Not a schema yet: the flags reach a client in the result of a push (`SyncOperationFlag`), and the
// reads of a sale add the schema. Declared in alphabetical order, so a set of them is stored in the
// order that the flags of a shift are stored in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
