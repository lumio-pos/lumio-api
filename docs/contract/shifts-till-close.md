# Shifts and till close contract draft

Release 1, built. Paths, the envelope, paging, money, dates and names follow `conventions.md`. Business dates are plain `YYYY-MM-DD` strings (`format: date`) derived on the server from the outlet's cut-off (team item 21). Instants are RFC 3339 UTC (`format: date-time`). Ids are UUIDs.

## Scope

- A shift belongs to the till (the cashier device), records who opened it and who closed it, and must be open to sell. Basis: owner decision, 11 December 2026.
- Shift open, pay-in, pay-out and close are made on the device, also offline, and reach the server through the sync operation log, not through HTTP routes. The server never drops a pushed fact: an op that conflicts with the shift state is accepted and flags the shift (`ShiftFlag`). Basis: owner decision on the custom op log (11 December 2026) and `client-needs.md`, "Shifts and cash". The server keeps expected cash from the synced ops (assessment in `fnb-and-retail-logic.md`).
- The back office and the owner app read shifts, their cash movements and the data of the printed shift report over HTTP. Basis: Proposal (O1.SHF).
- Proposal (C17): a cash refund made on the cashier device, online or offline, leaves that device's open shift, so the refund lowers its expected cash. For a refund made in the back office the manager names an open shift of the sale's outlet. With none open, a cash refund from the back office is refused and the manager pays back with another tender.
- Till close is a day-close report per outlet and business date with totals per tender and the non-cash tenders with their reference numbers. There is no day lock in release 1. Basis: owner decision, 11 December 2026. The totals, the cash summary and the non-cash list all cover the shifts whose business date is the day. A refund with a `shiftId` counts in the day of that shift. A refund with no `shiftId`, which is a non-cash refund made without a shift, counts in the day close of the refund's own business date. Proposal (C16).
- Matching of non-cash tenders is manual and outside the app. The report lists each non-cash tender with its reference number, and nothing records a tender as matched. Basis: team item 26, working default (list only).
- Each device's last sync is listed in the report, and a device that has not synced since the business day ended may hold sales the server cannot see, so the report flags it. Proposal (24). `client-needs.md`, "Rollups, day close and stale devices", calls it assessment.
- Proposal (O7): a device that cannot sell (read-only tenant or locked device) may still close its shift, add pay-ins and pay-outs and print reports. The server takes every op type from such a device.
- A manager force-closes a shift on a lost device through one route. Proposal (C30).

## Resources

Every list item below is the data inside `result`. Enum values are snake_case.

### StaffRef

Who did something. Shared with the staff area.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | | Staff profile id. |
| name | string | nullable | 1 to 100 chars | Display name now, not a snapshot. Null when the tenant holds no profile with this id, because a till can push an id the server never had. Settled by the session on 20 December 2026 (LUM-56). |

### ShiftStatus (enum)

- `open`: opened and not closed.
- `closed`: closed by the device or by the back office.

### ShiftCloseSource (enum)

- `device`: closed on the cashier device and synced.
- `back_office`: closed by a manager with `forceCloseShift`.

### ShiftFlag (enum)

A flag marks a fact the server accepted but that the owner should look at.

- `second_open_on_device`: a `shift.open` arrived while another shift of the same device was still open. Both shifts are kept, and sales that name either one are accepted.
- `ops_after_close`: a `shift.close`, `cash_movement.create`, `sale.create` or `refund.create` arrived for a shift that was already closed, including by `forceCloseShift`. The cash movement, and the cash of a sale or a refund that names the shift, count in `expectedCash`. A second close is handled by Proposal (C82): the shift shows the device's count, both closes are kept and the shift is flagged.
- `staff_lacked_permission`: the role of the staff member lacked the permission the op needed when the server received it, so a role changed since can cause the flag (C10). Spelled as in `SaleFlag`.
- `clock_out_of_range`: the device time of the op is more than 5 minutes after the time the server received it, or more than 7 days before (C68). Spelled as in `SaleFlag`. Settled by the session on 20 December 2026 (LUM-56).
- `unknown_reference`: the op names a shift or a staff member the server does not know. A close or a movement that arrives before its `shift.open` is one case, and a `shift.open` that finds such an op already kept is another. So is a `refund.create` that the server cannot store, because it does not know the sale, a line, the tender or the staff member (LUM-140). Spelled as in `SaleFlag`. Settled by the session on 20 December 2026 (LUM-56).
- `value_out_of_range`: an amount or a note is outside what a till is meant to send (`E-150011`). The value is kept as sent. A movement with a `reason` the server does not know gets it too, and the reason is stored as null. Spelled as in `SaleFlag`. Settled by the session on 20 December 2026 (LUM-56).

### Shift

One shift of one till. It lags the device by the time the device has not synced.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | made on the device | Shift id. |
| outletId | string, uuid | required | | Outlet of the device. |
| deviceId | string, uuid | required | | The till. |
| deviceName | string | required | | Device name now. |
| status | ShiftStatus | required | | State. |
| businessDate | string, date | required | | Business date of `openedAt` by the outlet cut-off. A shift open across the cut-off keeps this date and is not split. Proposal (C16). |
| openedAt | string, date-time | required | device clock | When the device opened it. |
| openReceivedAt | string, date-time | required | server clock | When the server received the open op. |
| openedBy | StaffRef | required | | Who opened it. |
| openingFloat | integer, int64 | required | | Cash in the drawer at open. A negative value is kept and flagged `value_out_of_range`. |
| expectedCash | integer, int64 | required | | Opening float plus cash sales, minus cash refunds, plus pay-ins, minus pay-outs. Kept on the shift and updated when a sale, refund or cash movement of the shift is ingested. |
| closedAt | string, date-time | nullable | null while open | Device clock at close. For `back_office` it is the server clock. |
| closeReceivedAt | string, date-time | nullable | | Server clock when the close was received. |
| closedBy | StaffRef | nullable | | Who closed it. |
| closeSource | ShiftCloseSource | nullable | | Where the close came from. |
| countedCash | integer, int64 | nullable | | Cash counted at close. A negative value is kept and flagged `value_out_of_range`. |
| cashDifference | integer, int64 | nullable | | `countedCash` minus `expectedCash`. Negative is a shortage. Null while open. |
| flags | array of ShiftFlag | required | empty when none | Facts the server accepted and flagged. |
| forceCloseNote | string | nullable | max 200 | The reason the manager gave in `forceCloseShift`. Null while open and when `closeSource` is `device`. |

### ShiftCashBreakdown

The parts of `expectedCash`.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| cashSales | integer, int64 | required | | Cash tendered for sales, less change given: the sum of the `amount` of the cash payments of the sales. |
| cashRefunds | integer, int64 | required | | Cash paid back in refunds. |
| payIns | integer, int64 | required | | Sum of pay-ins. A pay-in below 1 that a till sent is kept and added as sent. |
| payOuts | integer, int64 | required | | Sum of pay-outs. A pay-out below 1 that a till sent is kept and added as sent. |

### TenderTotal

Totals of one tender. Shared with the sales and tender areas.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| tenderId | string, uuid | required | | Tender. |
| tenderName | string | required | max 1000 chars | Name as the till sent it in the latest sale, by `soldAt`, that was paid with this tender, and the name the tender has now for a tender that was only refunded. May be empty, because a till's text is kept as sent. Settled by the session on 21 December 2026 (LUM-64). |
| kind | TenderKind | required | | Kind of tender, `cash` for the cash tender. `TenderKind` is defined in `selling-settings.md`. It is the kind of the same payment, as the till sent it, which is what `cashSales` follows, and for a tender that was only refunded the kind of the refund. A row is grouped by tender id, so a till that sends one tender id with two kinds still gets one row, and the payment list uses the kind of each payment. Settled by the session on 21 December 2026 (LUM-64). |
| paymentCount | integer | required | min 0 | Number of payments. |
| paidAmount | integer, int64 | required | | Sum of the payments, the `amount` of each, which for cash is net of change and is never reduced by the change again. A till can send an amount below 1 and it is kept, so there is no minimum. Settled by the session on 21 December 2026 (LUM-64). |
| refundedAmount | integer, int64 | required | min 0 | Sum paid back to this tender. |
| netAmount | integer, int64 | required | | `paidAmount` minus `refundedAmount`. |

A tender with a refund and no payment in the scope has `paymentCount` 0 and `paidAmount` 0, and a refund of 0 adds no row. Settled by the session on 21 December 2026 (LUM-64).

### ShiftDetail

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shift | Shift | required | | The shift. |
| cashBreakdown | ShiftCashBreakdown | required | | Parts of expected cash. |
| tenderTotals | array of TenderTotal | required | one per tender used | Totals per tender in this shift: its payments, and the refunds that name it. `getShift`, `forceCloseShift` and `getShiftReport` all fill it. Ordered by `tenderName`. Settled by the session on 21 December 2026 (LUM-64). |

### CashMovementKind (enum)

- `pay_in`: cash put in the drawer. Made on the device. A cash withdrawal (tarik tunai) that the customer takes back is a refund and a `pay_in` of the amount ([sales-refunds.md](sales-refunds.md), "Refund of a service").
- `pay_out`: cash taken out. Made on the device.
- `cash_refund`: cash paid back for a refund. Written by the server, for `createRefund` and for a pushed `refund.create`, with the id of the refund. For a refund made on a device it goes in that device's open shift. For a back-office refund it goes in the shift the manager names (C17). The device receives the one of `createRefund` by pull and counts it once, by its id (`sync.md`, "How a till refunds"). The till pulls right after a cash refund it made and, while online, before it shows the difference at a close. `createRefund` never sets `ops_after_close`: the shift it names must be open, and it is read under the lock of the close, so the cash refund either lands before a close or is refused with `E-400007`. Settled by the session on 21 December 2026 (LUM-74). A `refund.create` that arrives after the close still counts and sets it. Settled by the session on 23 December 2026 (LUM-140).

### CashMovementReason (enum)

- `stock_purchase`: goods bought for the shop to sell. The name of the seller goes in the note.
- `expense`: a cost of the shop, such as electricity. The only reason that lowers the net profit.
- `bank_deposit`: cash taken to the bank of the shop.
- `owner_withdrawal`: cash the owner took.
- `float_added`: change money added to the drawer.
- `cash_withdrawal`: cash handed to a customer who paid for it by transfer or QRIS.
- `other`: anything else.

A reason is not tied to a direction, because the opposite record of a mistake carries the same reason. Decided by the owner on 23 December 2026 (LUM-129).

### CashMovement

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | made on the device, and the id of the refund for a `cash_refund` | Movement id. |
| shiftId | string, uuid | required | | Shift. |
| kind | CashMovementKind | required | | Kind. |
| amount | integer, int64 | required | | Positive when the till is right. The kind gives the direction. An amount below 1 that a till sent is kept and flags the shift `value_out_of_range`. |
| note | string | nullable | | Text typed by the cashier, 1 to 200 characters when the till is right. Required for `pay_in` and `pay_out`, because the owner checks why cash moved. Null for `cash_refund`. A note that is empty, blank, over 200 characters or holds a control character is kept as sent and flags the shift `value_out_of_range`. Proposal (C32). |
| reason | CashMovementReason | nullable | | Why the cash moved. Null for `cash_refund` and for a record of a till that sends no reason. |
| createdBy | StaffRef | required | | Staff member signed in. For a cash refund, the one who made the refund, also from the back office. |
| createdAt | string, date-time | required | device clock, server clock for a `cash_refund` of `createRefund` | When it was made. |
| receivedAt | string, date-time | required | server clock | When the server received it. |

### ShiftReport

Data of the printed shift report. It is `ShiftDetail` plus these fields, computed on the server. The device prints its own copy from local data at close.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| outletName | string | required | | Outlet name. |
| timeZone | string | required | IANA name | Outlet time zone, for showing instants: the zone in force when the shift opened. Settled by the session on 21 December 2026 (LUM-64). |
| salesCount | integer | required | min 0 | Sales of the shift, whatever their status. Settled by the session on 21 December 2026 (LUM-64). |
| totalAmount | integer, int64 | required | | Sum of order totals after discount and tax, without the money of `passThroughAmount`. A till can send a negative amount and it is kept, so there is no minimum. Settled by the session on 21 December 2026 (LUM-64). |
| passThroughAmount | integer, int64 | required | | The money of those sales that the shop only hands on (`sync.md`, "Money that only passes through"), before refunds. `totalAmount` leaves it out, and the two add up to the payments of the shift. No minimum, for the same reason. Settled by the session on 23 December 2026 (LUM-139). |
| discountAmount | integer, int64 | required | | Sum of discounts, as kept. No minimum, for the same reason. Settled by the session on 21 December 2026 (LUM-64). |
| taxAmount | integer, int64 | required | | PBJT collected, as kept. The bill calculation order is in `selling-settings.md`. No minimum. Settled by the session on 21 December 2026 (LUM-64). |
| cashMovements | array of CashMovement | required | oldest first | Every pay-in, pay-out and cash refund. |
| generatedAt | string, date-time | required | server clock | When computed. |

The five sales fields are owned by the sales and tax areas and follow their names.

### DayCloseDevice

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| deviceId | string, uuid | required | | Device that was enrolled to the outlet before `businessDayEndsAt` and did not leave the outlet before `businessDayStartsAt`: a device enrolled to another outlet before the day started books its later operations there, so it cannot hold the day's sales. A revoked device stays in the list until it confirms an empty outbox (`sync.md`, "pushOperations") after its revocation, or 7 days pass since it was revoked, which is the moment it can no longer push. Proposal (C118). Settled by the session on 21 December 2026 (LUM-64). |
| deviceName | string | required | | Name. |
| lastSyncAt | string, date-time | nullable | server clock | Time of the last push that reported `pendingOperationCount` 0 (`sync.md`), which is the `lastSyncAt` of the device. A pull, or a push that left ops in the outbox, does not move it. Null if it never did. A till with nothing to sell pushes an empty batch with `pendingOperationCount` 0 on a timer and once after each business-day cut-off (`sync.md`, "Device writes"), or this stays before `businessDayEndsAt` and the day stays incomplete. Proposal (24). Settled by the session on 21 December 2026 (LUM-64). |
| hasOpenShift | boolean | required | | An open shift of this business date or earlier is on this device, at this outlet. Settled by the session on 21 December 2026 (LUM-64). |
| mayHavePendingSales | boolean | required | | True when `lastSyncAt` is null or earlier than `businessDayEndsAt`. Sales of the day may still be on the device. A backlog that is still uploading keeps this true. It looks only at devices enrolled before the business day ended, so a device enrolled later never makes a past day incomplete. Proposal (24, C118). |

### DayCloseCashSummary

Sum over every shift of the business date.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| openingFloat | integer, int64 | required | | Sum of floats. |
| breakdown | ShiftCashBreakdown | required | | Sum of the parts. |
| expectedCash | integer, int64 | required | | Sum of expected cash. |
| countedCash | integer, int64 | nullable | null if a shift is still open or was closed with no count | Sum of counted cash. Null as soon as one shift of the day has no count, because the sum would be wrong. Settled by the session on 21 December 2026 (LUM-64). |
| cashDifference | integer, int64 | nullable | null when `countedCash` is null | `countedCash` minus `expectedCash`. |

A day with no shift adds up to 0 in every field, `countedCash` and `cashDifference` included. Settled by the session on 21 December 2026 (LUM-64).

### DayCloseReport

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| outletId | string, uuid | required | | Outlet. |
| businessDate | string, date | required | | The day. |
| timeZone | string | required | IANA name | Outlet time zone: the zone in force when the business day started. Settled by the session on 21 December 2026 (LUM-64). |
| businessDayStartsAt | string, date-time | required | | Start of the business day by the cut-off. |
| businessDayEndsAt | string, date-time | required | | End of the business day. |
| generatedAt | string, date-time | required | server clock | When the body was built. |
| isComplete | boolean | required | | True when no shift of the date is open and no device has `mayHavePendingSales`. `quarantinedOperationCount` and `unknownShiftOperationCount` do not change it. For the current business day it stays false while a device is listed, because the day has not ended. |
| tenderTotals | array of TenderTotal | required | | Totals per tender for the shifts whose `businessDate` is the day, refunds that carry a `shiftId` included, and the refunds with no `shiftId` whose own business date is the day. |
| cash | DayCloseCashSummary | required | | Cash summary over the shifts. |
| shifts | array of Shift | required | oldest first | Shifts opened on this business date. |
| devices | array of DayCloseDevice | required | | Devices of the outlet. |
| nonCashPaymentCount | integer | required | min 0 | Rows behind `listDayCloseTenderPayments`, with no filter. |
| quarantinedOperationCount | integer | required | min 0 | Quarantined sync ops of this outlet's devices whose op `createdAt` falls in the business day. Shown as a warning and never changes `isComplete`. A quarantined op is one the server could not read, so no sale can be made from it without a fix on the device, and a sale in it is not in the totals. Lumio staff review quarantined ops (C20). An op whose time the server could not read counts in the business day it arrived. Settled by the session on 21 December 2026 (LUM-64). |
| unknownShiftOperationCount | integer | required | min 0 | Sales of the outlet made on this business date that name a shift the server does not hold, plus the shift closes, cash movements and refunds the server set aside for such a shift and received on this business date. Their cash and payments are in no total. The count falls to 0 when the `shift.open` arrives. A warning only: it never changes `isComplete`, because a shift that never arrives would keep the day open for good. Not in `DayCloseSummary`. Answers a review comment of LUM-56. Settled by the session on 21 December 2026 (LUM-64). |

### DayCloseTenderPayment

One non-cash payment or refund, for checking against a bank statement or EDC slip.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| kind | DayCloseTenderPaymentKind | required | | Tells a payment taken from a refund paid out. |
| paymentId | string, uuid | required | | Payment, or the refund when `kind` is `refund`. |
| saleId | string, uuid | required | | Sale. |
| receiptNumber | string | required | | Receipt number of the sale. |
| shiftId | string, uuid | nullable | | Shift of the sale payment, or the shift of the refund. Null for a refund made without a shift. |
| deviceId | string, uuid | nullable | | Device that took it. Null for a refund made in the back office, which names no device. Settled by the session on 21 December 2026 (LUM-64). |
| tenderId | string, uuid | required | | Tender. |
| tenderName | string | required | max 1000 chars | Name as the till sent it with the payment. For a refund, the name the tender has now. May be empty. Settled by the session on 21 December 2026 (LUM-64). |
| amount | integer, int64 | required | | Amount paid in. For a row of kind `refund` it is the amount paid out. A till can send an amount below 1 and it is kept, so there is no minimum. A refund of 0 is not listed. Settled by the session on 21 December 2026 (LUM-64). |
| referenceNumber | string | nullable | max 1000 chars | Reference number the cashier typed, as the till sent it. Null if none. Settled by the session on 21 December 2026 (LUM-64). |
| paidAt | string, date-time | required | device clock | When paid: the till clock for a payment and for a pushed refund, the server clock for a refund of `createRefund`. Settled by the session on 21 December 2026 (LUM-64). |

### DayCloseTenderPaymentKind (enum)

- `sale_payment`: a non-cash payment of a sale.
- `refund`: a non-cash refund paid back to the customer.

### DayCloseSummary

One row of the day list.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | The day. |
| isComplete | boolean | required | | As in `DayCloseReport`. |
| openShiftCount | integer | required | min 0 | Open shifts. |
| pendingDeviceCount | integer | required | min 0 | Devices with `mayHavePendingSales`. |
| pendingDeviceNames | array of string | required | empty when none | The names now of those devices, in the order of `DayCloseReport.devices`. |
| cashDifference | integer, int64 | nullable | | Day cash difference, as in `DayCloseCashSummary`. Null if a shift is open or was closed with no count. Settled by the session on 21 December 2026 (LUM-64). |
| tenderTotals | array of TenderTotal | required | | Totals per tender, on the same basis as `DayCloseReport.tenderTotals`. |

### ShiftForceCloseRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| countedCash | integer, int64 | nullable | 0 to 10000000000000 | Cash counted by the manager. Null when nothing was counted, and then `cashDifference` stays null. |
| note | string | required | 1 to 200 chars | Why the shift was closed here. |

### Sync operations and payloads

The device sends `shift.open`, `shift.close` and `cash_movement.create` as operations of the sync log. They travel through `pushOperations` of `sync.md` and are not HTTP routes. `sync.md` owns the op wrapper (op id, device sequence, version, type, acknowledgement) and links to the three payload schemas below. The device is known from its credential, so no payload names it.

`ShiftOpenPayload`, op type `shift.open`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shiftId | string, uuid | required | unique per tenant | Id made on the device. |
| openedAt | string, date-time | required | device clock | When opened. |
| openedByStaffId | string, uuid | required | | Staff member who opened. |
| openingFloat | integer, int64 | required | -10000000000000 to 10000000000000 | Cash in the drawer. Below 0 is kept and flagged `value_out_of_range`. |

`ShiftClosePayload`, op type `shift.close`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shiftId | string, uuid | required | | Shift to close. |
| closedAt | string, date-time | required | device clock | When closed. |
| closedByStaffId | string, uuid | required | | Staff member who closed. |
| countedCash | integer, int64 | required | -10000000000000 to 10000000000000 | Cash counted. A count is required to close. Below 0 is kept and flagged `value_out_of_range`. Proposal (C31). |

`CashMovementCreatePayload`, op type `cash_movement.create`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| movementId | string, uuid | required | unique per tenant | Id made on the device. |
| shiftId | string, uuid | required | | Open shift. |
| kind | CashMovementKind | required | `pay_in` or `pay_out` only | Direction. `cash_refund` is written by the server and is `E-200003` in a pushed op. |
| amount | integer, int64 | required | -10000000000000 to 10000000000000 | Amount. Below 1 is kept and flagged `value_out_of_range`. |
| note | string | required | up to 1000 chars, no NUL | Text of the cashier. The till sends 1 to 200 characters. A note that is empty, blank, 201 to 1000 characters or holds a control character is kept and flagged `value_out_of_range`. A longer note, or one with a NUL, is `E-200003`. When the cashier types nothing, the till sends the label of the reason. |
| reason | CashMovementReason | optional | | Why the cash moved. A value the server does not know is stored as null and flagged `value_out_of_range`, never quarantined. Settled by the session on 23 December 2026 (LUM-134). |
| createdAt | string, date-time | required | device clock | When made. |
| createdByStaffId | string, uuid | required | | Staff member signed in. |

Ingest rules for the three operations:

- Each is idempotent: by `shiftId` for open and close, by `movementId` for a movement. A repeat acknowledges and changes nothing. An id that the server holds with other values is a clash: the op is quarantined with `E-200004` and nothing it wrote stays. The values compared are the ones the payload holds, and a repeat of the same values under another op id is `applied` with no flags and no audit entry. Settled by the session on 20 December 2026 (LUM-56). The `reason` of a movement is not compared. The first one stays. Settled by the session on 23 December 2026 (LUM-134).
- A wrong cash record is taken back by a second `cash_movement.create` with a new id, the other `kind`, the same amount and the same `reason`. The till makes it when the cashier cancels a record. Both records stay visible, and there is no cancel operation. Decided by the owner on 23 December 2026 (LUM-129).
- For a cash withdrawal (tarik tunai) the till sends the sale of the service and a `pay_out` with the reason `cash_withdrawal` and the receipt number in the note, and writes both to its outbox in one local transaction. Settled by the session on 23 December 2026 (LUM-134).
- A payload that is no JSON object of its type, a missing field, an id or an instant that is not valid, an amount beyond 10000000000000 in either direction or not an integer, a `kind` other than `pay_in` or `pay_out`, and a note with a NUL or over 1000 characters are `E-200003` and name the field as `<payload>.<field>`. Every other value problem is stored and flagged. Settled by the session on 20 December 2026 (LUM-56).
- The role permission (`shifts.open`, `shifts.close`, `shifts.cash-movement`) is checked on the device from its role snapshot. A pushed op made by a staff member whose role lacked the permission is accepted and flagged, because it is a fact that already happened. Proposal (C10).
- An op is never quarantined for a payload problem, so the sales of a shift are never held back. The sync area quarantines an op only when it cannot read it (`E-200002`, `E-200003`).
- The server derives `businessDate` and `openReceivedAt` on open. `businessDate` is the day of `openedAt` in the zone and with the cut-off that the outlet had at that instant, and it is kept, so a shift is never split by a later change. It stores `countedCash` on close and computes `cashDifference` from the ops it has, so a lost op shows as a difference. Settled by the session on 20 December 2026 (LUM-56).
- The outlet of a shift is the outlet of the enrolment named by `createdEpoch` of the op, which is not always the outlet of the till now.
- A `shift.close` or `cash_movement.create` that names a shift the server does not know is kept aside as the server read it (`E-150010`), and the result is `applied` with `unknown_reference`. A movement also counts at once, so the `shift.open` that follows starts with the cash that moved, and gets `unknown_reference` when an op was kept aside for its id. A kept close is not applied again, because its shift did not exist when it arrived, so the shift stays `open` after its late open, and until a manager closes it with `forceCloseShift` every later `shift.open` on that till is flagged `second_open_on_device`. When the open sums the early movements, it also flags `value_out_of_range` (`E-150011`) if one of them had an amount below 1 or a note outside the rule, because that cash is in `expectedCash`. The other flags of an early movement (`staff_lacked_permission`, `clock_out_of_range`, and the `value_out_of_range` of a `reason` the server does not know) stay on the push result and the audit entry of its own op and are not on the shift. Settled by the session on 20 December 2026 (LUM-56).
- A staff member the tenant does not hold (`E-150012`) flags `unknown_reference`, and a role without the permission flags `staff_lacked_permission`. The role is the one the profile holds when the op is ingested, and a profile that was deactivated since still counts. The Owner role holds every permission. Settled by the session on 20 December 2026 (LUM-56).
- A `shift.close` of a shift that was closed by the till already, with the same values, changes nothing. With other values the first close stays, the shift gets `ops_after_close`, and the values of the second are kept in the audit log. A close from the till after a force close replaces the count of the manager, sets `closeSource` to `device` with the `closedAt` and `closedBy` of the till, and flags `ops_after_close`. A close or a movement from another device than the one that opened the shift is applied with no flag of its own. Settled by the session on 20 December 2026 (LUM-56).
- `forceCloseShift` sets the close columns (`closedAt` and `closedBy` as the server clock and the user, `closeSource` `back_office`, the count) and adds no flag. It is recorded as the audit action `shift.force_close`. Settled by the session on 20 December 2026 (LUM-56).
- A shift op never takes a change version and never stamps a change, because no till pulls a shift.
- A `sale.create` adds the cash of its cash payments to `cashSales` of the shift it names, also when the shift is closed (the shift gets `ops_after_close` and the sale none) and when another device opened it (the sale gets `unknown_reference`). A sale that names a shift the server does not know is stored and flagged `unknown_reference` with `E-150010`, and the `shift.open` that follows starts with the cash of those sales in `cashSales`. The open adds no flag for them, because the sale carries it. Settled by the session on 21 December 2026 (LUM-59).
- A `refund.create` always takes its cash out of the shift it names, also when the shift is closed or another device opened it. When the server cannot store the refund, it writes only the `cash_refund` movement, keeps the op and flags the shift `unknown_reference` (`sync.md`, "How the server takes a refund"). For a shift the server does not know the op is kept too, and the `shift.open` that follows starts with the cash in `cashRefunds`. Settled by the session on 23 December 2026 (LUM-140).
- A till sends no `cash_movement.create` for the money that a refund, a swap or a wrong payment method pays back, because the refund moves that cash. When the customer takes a cash withdrawal back, the cash that comes into the drawer needs a `pay_in` of its own ([sales-refunds.md](sales-refunds.md), "Refund of a service"). Settled by the session on 23 December 2026 (LUM-140).
- A `shift.open` that arrives while the device has an open shift is kept, and the later shift gets `second_open_on_device`.
- A `shift.close` or movement for a shift that is already closed, also by `forceCloseShift`, is kept and counted, and the shift gets `ops_after_close`. When a device `shift.close` follows a force close, the shift shows the device's count, because it is the counted drawer. Proposal (C82).
- The owner app gets a push when a shift closes (team item 24, push area).
- Selling is blocked on a read-only tenant or a locked device. Open, close and movement ops made before or during the block are accepted. Proposal (O7).

## Operations

Rules shared by every operation below:

- Envelope, errors and request id: `conventions.md`, "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `invalid_cursor` and the 401 and 403 cases) are in "Shared failures". Paging and sort names: "Paging and sorting".
- Outlet scope: "Outlet scope". A shift looked up by its id in an outlet outside the caller's scope answers `E-150001`.
- Read-only tenant: every read here stays available, because reports and export stay available (`conventions.md`, "Read-only tenant"). `forceCloseShift` is a write and is refused with `tenant_read_only` unless it is on the allow-list there. Proposal (C1).
- Callers: the web back office with a session cookie, or the owner app with a bearer token (`conventions.md`, "Credentials and permissions"). `listShifts`, `getShiftReport` and the three day-close reads also serve a till for its staff member, for the outlet of the till only. Settled by the session on 25 December 2026 (LUM-297). Permission names are a proposal (O1.ROL).
- Tag: `shifts`, except the day-close routes, tag `till-close`. Error block for this area: `15`.

Area error codes:

- `E-150001`: shift not found.
- `E-150003`: the shift is already closed.

Op codes. They are flag reasons with no HTTP status, and refuse nothing. Each is the reason behind a flag of an op that ingest accepted. The server keeps it with the flag. `pushOperations` reports only the flag values in `flags` of the result (`sync.md`):

- `E-150010`: the shift is unknown to the server. Reported for `shift.close` and `cash_movement.create`, and for a `shift.open` whose id such an op or a `refund.create` named earlier. Flag `unknown_reference`.
- `E-150011`: a value is out of range. Reported for `openingFloat` below 0, `countedCash` below 0, a movement `amount` below 1, a movement `note` that is empty, blank, over 200 characters or holds a control character, and a movement `reason` the server does not know. Flag `value_out_of_range`.
- `E-150012`: the staff member is not in the tenant. Reported for any of the three ops, and for a `refund.create` that the server cannot store. Flag `unknown_reference`. Settled by the session on 20 December 2026 (LUM-56).

There is no daily rollup for the day close in release 1. Every figure of a day, closed and complete or not, is computed on each read from the shifts, sales, refunds and devices, because with no day lock a late sync or a refund changes a past day and a rollup would need invalidating on each. C57 does not apply to the day close. Settled by the session on 21 December 2026 (LUM-64).

A report call reads one snapshot of the database, so the totals, the shifts and the counts of one response add up even when a till pushes while it runs. Settled by the session on 21 December 2026 (LUM-64).

A report call has a statement limit of 10 seconds (C56), for each statement and not for the call. A statement that runs past it answers 503 `E-100004`, as every route does when a statement runs past its limit. Settled by the session on 21 December 2026 (LUM-64).

### listShifts

- Method and path: `GET /shifts`
- Caller: web back office, owner app, a till for its staff member.
- Permission: `shifts.view`.
- Request: query `outletId` (uuid, optional), `deviceId` (uuid, optional), `status` (`open` or `closed`, optional), `hasCashDifference` (boolean, optional: `true` lists the shifts whose `cashDifference` is not 0, `false` those where it is 0, and a shift that is open or was closed without a count is in neither), `businessDateFrom` and `businessDateTo` (inclusive, optional), `limit` (1 to 200, default 50), `cursor` (opaque, optional), `sort` (`openedAt` or `-openedAt`, default `-openedAt`).
- Response: 200, `result` is an array of `Shift`. Cursor paging with no total, because shifts keep growing.
- Errors: `invalid_query` for an unknown `status`, a bad date or `businessDateFrom` after `businessDateTo`. `invalid_cursor`. An `outletId` that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`.
- Rules: only outlets the caller's role covers. Reads the shifts as synced, so a shift on an offline device is missing or shows as open until it syncs.
- Status: Proposal (O1.SHF, O1.ROL).

### getShift

- Method and path: `GET /shifts/{shiftId}`
- Caller: web back office, owner app (after a shift-closed push).
- Permission: `shifts.view`.
- Request: path `shiftId` (uuid).
- Response: 200, `result` is `ShiftDetail`.
- Errors: 404 `E-150001`.
- Rules: `expectedCash` is the kept figure, updated as ops are ingested, so a shift that is still open shows the current one. `tenderTotals` is filled, as in `getShiftReport` (`forceCloseShift` too). Settled by the session on 21 December 2026 (LUM-64).
- Status: Proposal (O1.SHF, O1.ROL).

### listShiftCashMovements

- Method and path: `GET /shifts/{shiftId}/cash-movements`
- Caller: web back office, owner app.
- Permission: `shifts.view`.
- Request: path `shiftId`. Query `kind` (`CashMovementKind`, optional), `page` (default 1), `pageSize` (default 50), `sort` (`createdAt` or `-createdAt`, default `createdAt`).
- Response: 200, `result` is an array of `CashMovement`. Offset paging with a total, because one shift has a bounded number of movements.
- Errors: 404 `E-150001`. `invalid_query` for a bad `kind`, `page` or `pageSize`.
- Rules: includes `cash_refund` rows written by the refund flow.
- Status: Proposal (O1.SHF, C17, C32).

### getShiftReport

- Method and path: `GET /shifts/{shiftId}/report`
- Caller: web back office, owner app, a till for its staff member. The cashier prints its own copy offline from local data.
- Permission: `shifts.view`.
- Request: path `shiftId`.
- Response: 200, `result` is `ShiftReport`.
- Errors: 404 `E-150001`.
- Rules: computed on every read from synced data. It can differ from the slip the device printed, because a refund can still name the shift until the close of the till reaches the server and then lowers cash and tender totals (C17) and an op, a `refund.create` included, may reach the server after the close. `taxAmount` follows the bill order of Q21, with no cash rounding in release 1. Proposal (Q21). A refund counts in the shift it names, as `cashBreakdown` does (C16). C2, which keeps the sale's own date, applies to the sales reports, not here. `tenderTotals` holds the shift's payments and the refunds that name it. The shift is found as `getShift` finds it, so one outside the caller's outlets is 404. Settled by the session on 21 December 2026 (LUM-64).
- Status: Proposal (O1.SHF, O1.ROL, C2, C17, Q21).

### forceCloseShift

- Method and path: `POST /shifts/{shiftId}/close`. The last segment is an action, not a noun. Proposal (C85).
- Caller: web back office. Session cookie with CSRF token, and the `Origin` and Fetch Metadata checks (`conventions.md`, "Credentials and permissions").
- Permission: `shifts.force-close`.
- Request: path `shiftId`. Body `ShiftForceCloseRequest`.
- Response: 200, `result` is `ShiftDetail`, with `closeSource` `back_office`, `closedBy` the signed-in user and `closedAt` the server clock.
- Errors: 404 `E-150001`. 409 `E-150003` the shift is already closed. `invalid_body` for a field out of range.
- Rules: online only, like other staff management. A repeat on a closed shift answers 409. A later `shift.close`, `cash_movement.create`, `sale.create` or `refund.create` op from the device for this shift is accepted and sets `ops_after_close`. Without this route a shift on a lost device stays open forever. Written to the audit log.
- Status: Proposal (C30, C82, C1, C85, O1.ROL).

### getDayCloseReport

- Method and path: `GET /outlets/{outletId}/day-close-reports/{businessDate}`
- Tag: `till-close`
- Caller: web back office, owner app, a till for its staff member.
- Permission: `day-close-reports.view`.
- Request: path `outletId` (uuid), `businessDate` (date).
- Response: 200, `result` is `DayCloseReport`.
- Errors: an `outletId` that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`. `invalid_query` for a malformed date or a date after the outlet's current business date.
- Rules: the server applies the outlet cut-off and time zone (team item 21). Every day is computed from the synced data, with no rollup. The report changes when a stale device syncs, because there is no day lock in release 1. `isComplete` false means the owner should not treat the totals as final. Non-cash payments are listed by `listDayCloseTenderPayments`, and nothing records them as matched (team item 26). `tenderTotals`, `cash` and `shifts` cover the same shifts, those whose `businessDate` is the day, refunds with a `shiftId` included. A refund with no `shiftId` counts in `tenderTotals` and in the non-cash list of its own business date, and in no shift. Sales reports keep the sale's own date. Proposal (C16). A sale counts in the day of its shift, never by its own date, so a sale made after midnight on a shift opened before it, and a late sale pushed after the close, are in the day of the shift. A `businessDate` after the current business date of the outlet is `invalid_query`. Callers: the web back office and the owner app. Settled by the session on 21 December 2026 (LUM-64).
- Status: Decided for the report content, meaning totals per tender per outlet and business date (owner, 11 December 2026). Working default for the date handling (team item 21) and the matching (team item 26). Proposal (O1.SHF, 24, C16) for the device list with `lastSyncAt`, `isComplete`, `mayHavePendingSales`, `quarantinedOperationCount` and the embedded shifts.

### listDayCloseTenderPayments

- Method and path: `GET /outlets/{outletId}/day-close-reports/{businessDate}/non-cash-payments`
- Tag: `till-close`
- Caller: web back office with the session cookie, and a till for its staff member. A bearer token answers 401, settled by the session on 21 December 2026 (LUM-64).
- Permission: `day-close-reports.view`.
- Request: path `outletId`, `businessDate`. Query `tenderId` (uuid, optional), `referenceNumber` (string, optional, exact match, for finding a bank line), `hasReference` (boolean, optional, false finds payments with no reference number), `deviceId` (optional), `shiftId` (optional), `page` (default 1), `pageSize` (default 50), `sort` (`paidAt`, `amount`, `referenceNumber`, each with optional `-`, default `paidAt`). A tie is broken by `saleId`, then `paymentId`, in the same direction, and a row with no reference number comes last in either direction of `referenceNumber`. Settled by the session on 21 December 2026 (LUM-64).
- Response: 200, `result` is an array of `DayCloseTenderPayment`. Offset paging with a total, because one outlet day is a bounded list.
- Errors: an `outletId` that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`. `invalid_query` for a bad filter or date.
- Rules: cash is never listed. Non-cash refunds are listed as rows of kind `refund`. Covers the shifts whose `businessDate` is the day, as `tenderTotals` does, and the refunds with no `shiftId` whose own business date is the day. A refund of 0 is not listed. A filter id that is not a UUID is `invalid_query`. Read only: no way to mark a payment matched in release 1 (team item 26).
- Status: Working default (team item 26, list only).

### listDayCloseReports

- Method and path: `GET /outlets/{outletId}/day-close-reports`
- Tag: `till-close`
- Caller: web back office, owner app, a till for its staff member.
- Permission: `day-close-reports.view`.
- Request: path `outletId`. Query `businessDateFrom` and `businessDateTo` (inclusive, both required), `page` (default 1), `pageSize` (default 31), `sort` (`businessDate` or `-businessDate`, default `-businessDate`).
- Response: 200, `result` is an array of `DayCloseSummary`, one per business date in the range, newest first by default. Offset paging with a total.
- Errors: an `outletId` that the caller does not hold, an unknown or foreign id included, answers 403 `E-180002`. `invalid_query` when a date is bad or `businessDateFrom` is after `businessDateTo`, when the range is more than 93 days, when `businessDateTo` is after the current business date of the outlet, or for an unknown `sort`.
- Rules: lets the owner see which days are incomplete without opening each one. Every day is computed on each read, as in `getDayCloseReport`, and `meta.total` is the number of days in the range. Settled by the session on 21 December 2026 (LUM-64).
- Status: Proposal (O1.SHF).

## Open questions

Questions and their proposed answers are in `questions.md`. This file uses these rows:

| Local id | Row in `questions.md` |
|---|---|
| O7 | O7 |
| Billing N5 | C1 |
| O1 | O1.SHF |
| Q21 | Q21 |
| R7 | C2 |
| Team 26 | 3, 16, 26 |
| Team 20 | 20 |
| Team 24 | 24 |
| N1 | C30 |
| N2 | C31 |
| N3 | C32 |
| N4 | C10 |
| N5 | O1.ROL |
| N6 | C16 |
| N7 | C17 |
| N8 | 24 |
| N10 | C82 |
| N11 | C85 |
| Day-close device list | C118 |
