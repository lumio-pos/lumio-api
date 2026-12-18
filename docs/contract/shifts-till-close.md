# Shifts and till close contract draft

Design draft for the owner to review. Paths carry the `/api` prefix (team item 22). Money is whole rupiah as a JSON integer with `format: int64` (team item 18). Business dates are plain `YYYY-MM-DD` strings (`format: date`) derived on the server from the outlet's cut-off (team item 21). Instants are RFC 3339 UTC (`format: date-time`). Ids are UUIDs.

## Scope

- A shift belongs to the till (the cashier device), records who opened it and who closed it, and must be open to sell. Basis: owner decision, 11 December 2026.
- Shift open, pay-in, pay-out and close are made on the device, also offline, and reach the server through the sync operation log, not through HTTP routes. The server never drops a pushed fact: an op that conflicts with the shift state is accepted and flags the shift (`ShiftFlag`). Basis: owner decision on the custom op log (11 December 2026) and `client-needs.md`, "Shifts and cash". The server recomputes expected cash from the synced ops (assessment in `fnb-and-retail-logic.md`).
- The back office and the owner app read shifts, their cash movements and the data of the printed shift report over HTTP. Basis: proposal (O1, first slice).
- Proposal (C17): a cash refund made on the cashier device leaves that device's open shift, so the refund lowers its expected cash. The owner decision of 18 December 2026 (C25) lets the cashier app refund while online and says nothing on the shift. Which shift the cash of a refund made in the back office leaves is N7, and is not decided.
- Till close is a day-close report per outlet and business date with totals per tender and the non-cash tenders with their reference numbers. There is no day lock in release 1. Basis: owner decision, 11 December 2026. The totals, the cash summary and the non-cash list all cover the shifts whose business date is the day (C16, proposal).
- Matching of non-cash tenders is manual and outside the app. The report lists each non-cash tender with its reference number, and nothing records a tender as matched. Basis: team item 26, working default A.
- Each device's last sync is listed in the report, and a device that has not synced since the business day ended may hold sales the server cannot see, so the report flags it. Basis: proposal. `client-needs.md`, "Rollups, day close and stale devices", calls it assessment.
- What an open shift does when selling is blocked is open and is not decided here. Basis: O7, an owner question in `docs/open-questions.md` that the sync and billing drafts also wait on.
- A back-office force close of a shift on a lost device is one proposed route. Basis: proposal, new question.

## Resources

Error and envelope schemas are not repeated. Every list item below is the data inside `result`. Paging names are a proposal inside team item 20: offset lists take `page` and `pageSize` and put `page`, `pageSize` and `total` in `meta`. Cursor lists take `cursor` and `limit` and put `nextCursor` and `hasMore` in `meta`. `result` is the array. Enum values are snake_case.

### StaffRef

Who did something. Shared with the staff area.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | | Staff profile id. |
| name | string | required | 1 to 100 chars | Display name now, not a snapshot. |

### ShiftStatus (enum)

- `open`: opened and not closed.
- `closed`: closed by the device or by the back office.

### ShiftCloseSource (enum)

- `device`: closed on the cashier device and synced.
- `back_office`: closed by a manager with `forceCloseShift`.

### ShiftFlag (enum)

A flag marks a fact the server accepted but that the owner should look at.

- `second_open_on_device`: a `shift.open` arrived while another shift of the same device was still open. Both shifts are kept, and sales that name either one are accepted.
- `ops_after_close`: a `shift.close` or `cash_movement.create` arrived for a shift that was already closed, including by `forceCloseShift`. The cash movement counts in `expectedCash`. What happens to a second close is N10.

### Shift

One shift of one till. Recomputed from synced ops, so it lags the device by the time the device has not synced.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | made on the device | Shift id. |
| outletId | string, uuid | required | | Outlet of the device. |
| deviceId | string, uuid | required | | The till. |
| deviceName | string | required | | Device name now. |
| status | ShiftStatus | required | | State. |
| businessDate | string, date | required | | Business date of `openedAt` by the outlet cut-off. See open question N6. |
| openedAt | string, date-time | required | device clock | When the device opened it. |
| openReceivedAt | string, date-time | required | server clock | When the server received the open op. |
| openedBy | StaffRef | required | | Who opened it. |
| openingFloat | integer, int64 | required | min 0 | Cash in the drawer at open. |
| expectedCash | integer, int64 | required | | Opening float plus cash sales, minus cash refunds, plus pay-ins, minus pay-outs, from ops synced so far. |
| closedAt | string, date-time | nullable | null while open | Device clock at close. For `back_office` it is the server clock. |
| closeReceivedAt | string, date-time | nullable | | Server clock when the close was received. |
| closedBy | StaffRef | nullable | | Who closed it. |
| closeSource | ShiftCloseSource | nullable | | Where the close came from. |
| countedCash | integer, int64 | nullable | min 0 | Cash counted at close. |
| cashDifference | integer, int64 | nullable | | `countedCash` minus `expectedCash`. Negative is a shortage. Null while open. |
| flags | array of ShiftFlag | required | empty when none | Facts the server accepted and flagged. |

### ShiftCashBreakdown

The parts of `expectedCash`.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| cashSales | integer, int64 | required | min 0 | Cash tendered for sales, less change given. |
| cashRefunds | integer, int64 | required | min 0 | Cash paid back in refunds. |
| payIns | integer, int64 | required | min 0 | Sum of pay-ins. |
| payOuts | integer, int64 | required | min 0 | Sum of pay-outs. |

### TenderTotal

Totals of one tender. Shared with the sales and tender areas.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| tenderId | string, uuid | required | | Tender. |
| tenderName | string | required | | Name when the payment was taken. |
| kind | TenderKind | required | | Kind of tender, `cash` for the cash tender. Values are owned by the tender area. |
| paymentCount | integer | required | min 0 | Number of payments. |
| paidAmount | integer, int64 | required | min 0 | Sum of payments. For cash, net of change. |
| refundedAmount | integer, int64 | required | min 0 | Sum paid back to this tender. |
| netAmount | integer, int64 | required | | `paidAmount` minus `refundedAmount`. |

### ShiftDetail

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shift | Shift | required | | The shift. |
| cashBreakdown | ShiftCashBreakdown | required | | Parts of expected cash. |
| tenderTotals | array of TenderTotal | required | one per tender used | Totals per tender in this shift. |

### CashMovementKind (enum)

- `pay_in`: cash put in the drawer. Made on the device.
- `pay_out`: cash taken out. Made on the device.
- `cash_refund`: cash paid back for a refund. Written by the server in the refund flow of the sales area, never pushed by the device. Proposal (C17): for a refund made on a device it goes in that device's open shift. For a back-office refund the shift is N7. The device receives it by pull (sync N13).

### CashMovement

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | made on the device, or by the server for a refund | Movement id. |
| shiftId | string, uuid | required | | Shift. |
| kind | CashMovementKind | required | | Kind. |
| amount | integer, int64 | required | min 1 | Always positive. The kind gives the direction. |
| note | string | nullable | max 200 chars | Reason typed by the cashier. Always set for `pay_in` and `pay_out` (C32). Null for `cash_refund`. See N3. |
| createdBy | StaffRef | required | | Staff member signed in. |
| createdAt | string, date-time | required | device clock | When it was made. |
| receivedAt | string, date-time | required | server clock | When the server received it. |

### ShiftReport

Data of the printed shift report, computed on the server. The device prints its own copy from local data at close.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shift | Shift | required | | The shift. |
| outletName | string | required | | Outlet name. |
| timeZone | string | required | IANA name | Outlet time zone, for showing instants. |
| salesCount | integer | required | min 0 | Paid sales in the shift. |
| totalAmount | integer, int64 | required | | Sum of order totals after discount and tax. |
| discountAmount | integer, int64 | required | min 0 | Sum of discounts. |
| taxAmount | integer, int64 | required | min 0 | PBJT collected. |
| cashBreakdown | ShiftCashBreakdown | required | | Parts of expected cash. |
| tenderTotals | array of TenderTotal | required | | Totals per tender. |
| cashMovements | array of CashMovement | required | oldest first | Every pay-in, pay-out and cash refund. |
| generatedAt | string, date-time | required | server clock | When computed. |

The four sales fields are owned by the sales and tax areas and follow their names. Their first slice is a proposal (O1).

### DayCloseDevice

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| deviceId | string, uuid | required | | Enrolled, not revoked, device of the outlet. |
| deviceName | string | required | | Name. |
| lastSyncAt | string, date-time | nullable | server clock | Time of the last push that reported `pendingOperationCount` 0 (sync area). A pull, or a push that left ops in the outbox, does not move it. Null if it never did. Proposal (N8). |
| hasOpenShift | boolean | required | | An open shift of this business date or earlier is on this device. |
| mayHavePendingSales | boolean | required | | Proposal (N8). True when `lastSyncAt` is null or earlier than `businessDayEndsAt`. Sales of the day may still be on the device. `lastSyncAt` moves only on a push with an empty outbox, so a backlog that is still uploading keeps this true. |

### DayCloseCashSummary

Sum over every shift of the business date.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| openingFloat | integer, int64 | required | | Sum of floats. |
| breakdown | ShiftCashBreakdown | required | | Sum of the parts. |
| expectedCash | integer, int64 | required | | Sum of expected cash. |
| countedCash | integer, int64 | nullable | null if a shift is still open | Sum of counted cash. |
| cashDifference | integer, int64 | nullable | | `countedCash` minus `expectedCash`. |

### DayCloseReport

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| outletId | string, uuid | required | | Outlet. |
| businessDate | string, date | required | | The day. |
| timeZone | string | required | IANA name | Outlet time zone. |
| businessDayStartsAt | string, date-time | required | | Start of the business day by the cut-off. |
| businessDayEndsAt | string, date-time | required | | End of the business day. |
| generatedAt | string, date-time | required | server clock | When computed. The report is recomputed on every read, because there is no day lock. |
| isComplete | boolean | required | | True when no shift of the date is open, no device has `mayHavePendingSales` and `quarantinedOperationCount` is 0. |
| tenderTotals | array of TenderTotal | required | | Totals per tender for the shifts whose `businessDate` is the day, refunds that carry a `shiftId` included (C16). |
| cash | DayCloseCashSummary | required | | Cash summary over the shifts. |
| shifts | array of Shift | required | oldest first | Shifts opened on this business date. See N6. |
| devices | array of DayCloseDevice | required | | Devices of the outlet. |
| nonCashPaymentCount | integer | required | min 0 | Rows behind `listDayCloseTenderPayments`. |
| quarantinedOperationCount | integer | required | min 0 | Quarantined sync ops of this outlet's devices that nobody has resolved and whose op `createdAt` falls in the business day. A sale in a quarantined op is not in the totals. Above 0 makes `isComplete` false. Proposal (sync N2). |

### DayCloseTenderPayment

One non-cash payment or refund, for checking against a bank statement or EDC slip.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| kind | string, enum `DayCloseTenderPaymentKind` | required | | Proposal. `sale_payment` or `refund`. Tells a payment taken from a refund paid out. |
| paymentId | string, uuid | required | | Payment, or the refund when `kind` is `refund`. |
| saleId | string, uuid | required | | Sale. |
| receiptNumber | string | required | | Receipt number of the sale. |
| shiftId | string, uuid | required | | Shift of the sale. |
| deviceId | string, uuid | required | | Device that took it. |
| tenderId | string, uuid | required | | Tender. |
| tenderName | string | required | | Name when paid. |
| amount | integer, int64 | required | min 1 | Amount paid in. For a row of kind `refund` it is the amount paid out. |
| referenceNumber | string | nullable | max 64 chars | Reference number the cashier typed. Null if none. |
| paidAt | string, date-time | required | device clock | When paid. |

### DayCloseTenderPaymentKind (enum)

Proposal.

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
| cashDifference | integer, int64 | nullable | | Day cash difference. Null if a shift is open. |
| tenderTotals | array of TenderTotal | required | | Totals per tender, on the same basis as `DayCloseReport.tenderTotals`. |

### ShiftForceCloseRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| countedCash | integer, int64 | nullable | min 0 | Cash counted by the manager. Null when nothing was counted, and then `cashDifference` stays null. |
| note | string | required | 1 to 200 chars | Why the shift was closed here. |

### Sync op payloads

These are the payloads inside the sync push (the sync area owns the op wrapper and its envelope: op id, device sequence, version, type, acknowledgement). The device is known from its credential, so no payload names it.

`ShiftOpenPayload`, op type `shift.open`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shiftId | string, uuid | required | unique per tenant | Id made on the device. Ingest upserts by it. |
| openedAt | string, date-time | required | device clock | When opened. |
| openedByStaffId | string, uuid | required | | Staff member who opened. |
| openingFloat | integer, int64 | required | min 0 | Cash in the drawer. |

`ShiftClosePayload`, op type `shift.close`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| shiftId | string, uuid | required | | Shift to close. |
| closedAt | string, date-time | required | device clock | When closed. |
| closedByStaffId | string, uuid | required | | Staff member who closed. |
| countedCash | integer, int64 | required | min 0 | Cash counted. |

`CashMovementCreatePayload`, op type `cash_movement.create`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| movementId | string, uuid | required | unique per tenant | Id made on the device. |
| shiftId | string, uuid | required | | Open shift. |
| kind | CashMovementKind | required | `pay_in` or `pay_out` only | Direction. |
| amount | integer, int64 | required | min 1 | Amount. |
| note | string | required | 1 to 200 chars | Reason. |
| createdAt | string, date-time | required | device clock | When made. |
| createdByStaffId | string, uuid | required | | Staff member signed in. |

## Operations

Common to every HTTP operation below: path ids belong to the caller's tenant or the answer is 404 (row-level security). Shared errors: 401 unauthenticated and 403 missing permission (block 11, auth area), 500 `E-100001`, 503 `E-100004`. A bad body, an invalid query or path parameter and an invalid cursor use the shared block 10 codes, not assigned yet. A 400 names the `field`. An outlet outside the caller's scope answers 403 with a block 11 code, in every operation that takes an outlet in its path or query. Tag for all: `shifts`, except the day-close routes, tag `till-close`. Error block for this area: `15`.

Area error codes:

- `E-150001`: shift not found.
- `E-150003`: the shift is already closed.

Op codes. Both are flag reasons, with no HTTP status, and refuse nothing. Each is the reason behind a flag of an op that ingest accepted. `pushOperations` reports it as the `code` of a `SyncOperationError` in an `applied` result (`sync.md`):

- `E-150010`: the shift is unknown to the server.
- `E-150011`: an amount is out of range.

Ops that conflict with the shift state are not rejected. They are accepted and flag the shift (`ShiftFlag`), so no cash fact and no sale is lost. The sync area quarantines an op only when it cannot read it (`E-200002`, `E-200003`), so the problems these codes name do not quarantine an op.

### Sync op: shift.open

- Transport: the sync operation log (sync area), not an HTTP route. Overlap with the sync push drafter.
- Tag: sync.
- Caller: cashier device, online or offline. Pushed later.
- Auth and permission: device credential. Role permission `shifts.open` checked on the device from the role snapshot (name proposed, N5). See N4 for the server side.
- Request: `ShiftOpenPayload`.
- Response: a per-op acknowledgement from the sync area.
- Flag reasons: `E-150011` `openingFloat` below 0, reported per op. The op is still accepted.
- Rules: a `shift.open` is never quarantined for a payload problem (sync area), so the sales of its shift are never held back. Idempotent by `shiftId`; a repeated op acknowledges and changes nothing. One open shift per device, so the device checks locally. If a second `shift.open` arrives while the device has an open shift, the server accepts it, keeps both shifts and sets `second_open_on_device` on the later one. Sales that name that shift are accepted as usual. The server derives `businessDate` and `openReceivedAt` on ingest. Opening a shift when the tenant is read-only or the device is locked is a device-side block (selling is blocked), see O7. A pushed op that was made before the block is accepted (assessment in `client-needs.md`, "Pushes from blocked devices").
- Status: Proposal. Waits on O1, O7, N4, N5.

### Sync op: cash_movement.create

- Transport: the sync operation log, not an HTTP route.
- Tag: sync.
- Caller: cashier device.
- Auth and permission: device credential. Role permission `shifts.cash-movement` checked on the device (N5).
- Request: `CashMovementCreatePayload`.
- Response: a per-op acknowledgement.
- Flag reasons: `E-150010` unknown shift. `E-150011` amount below 1. Both are reported per op, and the op is still accepted.
- Rules: idempotent by `movementId`. The device sequence puts it after its `shift.open`. A movement for a shift that is already closed, also by `forceCloseShift`, is accepted, counted in `expectedCash` and sets `ops_after_close` on the shift, so the owner can see it. Whether it is allowed while the tenant is read-only waits on O7.
- Status: Proposal. Waits on O1, O7, N3, N4, N5.

### Sync op: shift.close

- Transport: the sync operation log, not an HTTP route.
- Tag: sync.
- Caller: cashier device. The till takes the cash count first and then shows the difference. A count is required to close (C31, proposal).
- Auth and permission: device credential. Role permission `shifts.close` checked on the device (N5).
- Request: `ShiftClosePayload`.
- Response: a per-op acknowledgement.
- Flag reasons: `E-150010` unknown shift. `E-150011` `countedCash` below 0. Both are reported per op, and the op is still accepted.
- Rules: idempotent by `shiftId`. The server stores `countedCash` and computes `expectedCash` and `cashDifference` itself from the ops it has, so a lost op shows as a difference. A close that arrives for a shift a manager already closed with `forceCloseShift` is accepted and kept in the op log, and the shift gets `ops_after_close`. Which count the shift shows then is N10. The owner app gets a push when a shift closes (team item 24, push area). The close is the till close step of the owner decision of 11 December 2026. What a blocked device may do with an open shift is O7: this op is the one that waits most on it.
- Status: Proposal. Waits on O7, O1, N2, N4, N5, N10.

### listShifts

- Method and path: `GET /api/shifts`
- Tag: shifts
- Caller: web back office, owner app.
- Auth and permission: session cookie (web) or bearer token (owner app). Permission `shifts.view` (name proposed, N5).
- Request: query `outletId` (uuid, optional), `deviceId` (uuid, optional), `status` (`open` or `closed`, optional), `businessDateFrom` and `businessDateTo` (business dates, inclusive, optional), `limit` (1 to 200, default 50), `cursor` (opaque, optional), `sort` (`openedAt` or `-openedAt`, default `-openedAt`).
- Response: 200, `result` is an array of `Shift`. Cursor paging with no total, because shifts keep growing (team item 20). `meta` carries `nextCursor` and `hasMore`.
- Errors: 400 shared block 10 code, not assigned yet, for an unknown `status`, a bad date or `businessDateFrom` after `businessDateTo`, and for an invalid cursor. 404 outlets block 18 code, not assigned yet, when `outletId` is not found.
- Rules: only outlets the caller's role covers. Reads the shifts as synced, so a shift on an offline device is missing or shows as open until it syncs. Allowed when the tenant is read-only (reports and export stay available, owner decision on billing).
- Status: Proposal. Waits on O1, N5.

### getShift

- Method and path: `GET /api/shifts/{shiftId}`
- Tag: shifts
- Caller: web back office, owner app (after a shift-closed push).
- Auth and permission: as `listShifts`.
- Request: path `shiftId` (uuid).
- Response: 200, `result` is `ShiftDetail`.
- Errors: 404 `E-150001` shift not found.
- Rules: `expectedCash` is computed from the ops synced so far, so a shift that is still open shows the current figure. Allowed when read-only.
- Status: Proposal. Waits on O1, N5.

### listShiftCashMovements

- Method and path: `GET /api/shifts/{shiftId}/cash-movements`
- Tag: shifts
- Caller: web back office, owner app.
- Auth and permission: as `listShifts`.
- Request: path `shiftId`. Query `kind` (`CashMovementKind`, optional), `page` (from 1, default 1), `pageSize` (1 to 200, default 50), `sort` (`createdAt` or `-createdAt`, default `createdAt`).
- Response: 200, `result` is an array of `CashMovement`. Offset paging with a total, because one shift has a bounded number of movements (team item 20). `meta` carries `page`, `pageSize` and `total`.
- Errors: 404 `E-150001`. 400 shared block 10 code, not assigned yet, for a bad `kind`, `page` or `pageSize`.
- Rules: includes `cash_refund` rows written by the refund flow. Allowed when read-only.
- Status: Proposal. Waits on O1, N3, N5, N7.

### getShiftReport

- Method and path: `GET /api/shifts/{shiftId}/report`
- Tag: shifts
- Caller: web back office, owner app. The cashier prints its own copy offline from local data.
- Auth and permission: as `listShifts`.
- Request: path `shiftId`.
- Response: 200, `result` is `ShiftReport`.
- Errors: 404 `E-150001`.
- Rules: computed on every read from synced data. It can differ from the slip the device printed, because a refund made online after the close lowers cash and tender totals (N7) and an op may reach the server after the close. Allowed when read-only. Reports stay available after a lapse (owner decision, 10 December 2026).
- Status: Proposal. Waits on O1, N5, N7, R7, and the sales and tax fields on Q21.

### forceCloseShift

- Method and path: `POST /api/shifts/{shiftId}/close`. The last segment is an action, not a noun. See N11.
- Tag: shifts
- Caller: web back office.
- Auth and permission: session cookie with CSRF token (team item 23), and the `Origin` and Fetch Metadata checks that team item 23 requires on every unsafe method. Permission `shifts.force-close` (N5).
- Request: path `shiftId`. Body `ShiftForceCloseRequest`: `countedCash` (int64, min 0, optional, null means no count), `note` (string, 1 to 200 chars, required, why it was closed here).
- Response: 200, `result` is `ShiftDetail`, with `closeSource` `back_office`, `closedBy` the signed-in user and `closedAt` the server clock.
- Errors: 404 `E-150001`. 409 `E-150003` the shift is already closed. 400 shared block 10 code, not assigned yet, for a body field out of range.
- Rules: online only, like other staff management. Not idempotent for a different body: a repeat on a closed shift answers 409. A later `shift.close` or `cash_movement.create` op from the device for this shift is accepted and sets `ops_after_close`. Written to the audit log. Whether it is allowed while the tenant is read-only waits on billing N5. Whether this route should exist at all is N1.
- Status: Proposal. Waits on N1, N5, N10 and billing N5.

### getDayCloseReport

- Method and path: `GET /api/outlets/{outletId}/day-close-reports/{businessDate}`
- Tag: till-close
- Caller: web back office, owner app.
- Auth and permission: session cookie or bearer token. Permission `day-close-reports.view` (name proposed, N5).
- Request: path `outletId` (uuid), `businessDate` (date).
- Response: 200, `result` is `DayCloseReport`.
- Errors: 404 outlets block 18 code, not assigned yet, outlet not found. 400 shared block 10 code, not assigned yet, for a malformed date or a date after the outlet's current business date.
- Rules: the server applies the outlet cut-off and time zone (team item 21). The report is live and recomputed, and it changes when a stale device syncs, because there is no day lock in release 1. `isComplete` false means the owner should not treat the totals as final. Non-cash payments are listed by `listDayCloseTenderPayments`, and nothing records them as matched (team item 26). `tenderTotals`, `cash` and `shifts` cover the same shifts, those whose `businessDate` is the day, refunds with a `shiftId` included. Sales reports keep the sale's own date (C16). Which business date a refund counts on in sales reports is R7. Allowed when read-only.
- Status: Decided for the report content, meaning totals per tender per outlet and business date (owner, 11 December 2026). Working default for the date handling (team item 21) and the matching (team item 26). Proposal for the device list with `lastSyncAt`, `isComplete`, `mayHavePendingSales`, `quarantinedOperationCount` and the embedded shifts (N6, N8).

### listDayCloseTenderPayments

- Method and path: `GET /api/outlets/{outletId}/day-close-reports/{businessDate}/non-cash-payments`
- Tag: till-close
- Caller: web back office.
- Auth and permission: as `getDayCloseReport`.
- Request: path `outletId`, `businessDate`. Query `tenderId` (uuid, optional), `referenceNumber` (string, optional, exact match, for finding a bank line), `hasReference` (boolean, optional, false finds payments with no reference number), `deviceId` (optional), `shiftId` (optional), `page` (from 1, default 1), `pageSize` (1 to 200, default 50), `sort` (`paidAt`, `amount`, `referenceNumber`, each with optional `-`, default `paidAt`).
- Response: 200, `result` is an array of `DayCloseTenderPayment`. Offset paging with a total, because one outlet day is a bounded list (team item 20). `meta` carries `page`, `pageSize` and `total`.
- Errors: 404 outlets block 18 code, not assigned yet. 400 shared block 10 code, not assigned yet, for a bad filter or date.
- Rules: cash is never listed. Non-cash refunds are listed as rows of kind `refund`. Covers the shifts whose `businessDate` is the day, as `tenderTotals` does (C16). Read only: no way to mark a payment matched in release 1 (team item 26). Allowed when read-only.
- Status: Working default (team item 26, list only).

### listDayCloseReports

- Method and path: `GET /api/outlets/{outletId}/day-close-reports`
- Tag: till-close
- Caller: web back office, owner app.
- Auth and permission: as `getDayCloseReport`.
- Request: path `outletId`. Query `businessDateFrom` and `businessDateTo` (business dates, inclusive, both required), `page` (from 1, default 1), `pageSize` (1 to 200, default 31), `sort` (`businessDate` or `-businessDate`, default `-businessDate`).
- Response: 200, `result` is an array of `DayCloseSummary`, one per business date in the range, newest first by default. Offset paging with a total (team item 20). `meta` carries `page`, `pageSize` and `total`.
- Errors: 404 outlets block 18 code, not assigned yet. 400 shared block 10 code, not assigned yet, when a date is bad or `businessDateFrom` is after `businessDateTo`.
- Rules: lets the owner see which days are incomplete without opening each one. Allowed when read-only.
- Status: Proposal. Waits on O1.

## Open questions

| Id | Question | Who decides | Waits on it |
|---|---|---|---|
| O7 | Owner question in `docs/open-questions.md` that the sync and billing drafts also wait on: what a blocked device or a read-only tenant may still do, including whether an open shift can be closed and whether pay-ins and reports can be made. This draft picks none. | Owner | `shift.close`, `cash_movement.create`, `shift.open` |
| Billing N5 | Writes by a read-only tenant. Owned by the billing area. The read-only rule of `forceCloseShift` waits on it. | Owner (billing) | `forceCloseShift` |
| O1 | First slice of shifts, the shift report fields and the day list. | Owner | Every operation here |
| Q21 | The bill calculation order, for `taxAmount`. Release 1 has no cash rounding (assessment). | Owner | `getShiftReport` |
| R7 | Owned by sales-refunds: which business date a refund counts on. | Owner (sales-refunds) | `TenderTotal.refundedAmount`, `getDayCloseReport`, `getShiftReport` |
| Team 26 | Recording a tender as matched. Working default A (list only) is built here. If B is chosen, a matched flag and a write route are added. | Team | `listDayCloseTenderPayments`, `getDayCloseReport` |
| Team 20 | Names of the paging fields in `meta` and the sort parameter spelling. | Team | The list operations |
| Team 24 | Push when a shift closes, and the stale-device alert. | Team | `shift.close` |
| N1 | Does a manager force-close a shift whose device is lost or silent? Without it a shift stays open forever. | Owner | `forceCloseShift` |
| N2 | Is there a blind-close setting? Proposal (C31): no. The till takes the count first and then shows the difference, and a count is required to close. | Owner to confirm | `shift.close` |
| N3 | Is the note of a pay-in or pay-out required, and what is the length limit? Proposal (C32): required, 1 to 200 chars. | Owner to confirm | `cash_movement.create` |
| N4 | A pushed shift op made by a staff member whose role lacked the permission: refuse, or accept and flag? The proposal accepts and flags, so no cash fact is lost. | Team | All three ops |
| N5 | Names of the role permissions, proposed as `shifts.open`, `shifts.close`, `shifts.cash-movement`, `shifts.view`, `shifts.force-close` and `day-close-reports.view`, and which template has each. The list waits on the roles first slice (O1) and LUM-A-32. | Team (roles area) | All operations |
| N6 | A shift that is open across the business day cut-off: which business date does it belong to, and are its sales split? Proposal (C16): the shift takes the business date of its open time and is not split. `tenderTotals`, `cash` and `listDayCloseTenderPayments` all cover the shifts whose `businessDate` is the day, refunds with a `shiftId` included. Sales reports keep the sale's own date. | Owner to confirm | `getDayCloseReport`, `listDayCloseTenderPayments`, `Shift.businessDate` |
| N7 | Which shift the cash of a refund made in the back office leaves from. Proposal (C17): a refund made on a device leaves that device's open shift. For a back-office refund the manager names an open shift of the sale's outlet, and with none open a cash refund from the back office is refused, so the manager pays back with another tender. Shared with sales-refunds (C17). | Owner | `listShiftCashMovements`, `getShiftReport`, cash totals |
| N8 | When is a device stale for the alert and the report flag? The proposal flags a device whose last push with an empty outbox (`pendingOperationCount` 0) is older than the end of the business day and sets no hour threshold for alerts. | Team | `getDayCloseReport`, alert area |
| N10 | A `shift.close` that arrives after a manager closed the shift with `forceCloseShift`: which count does the shift show, the manager's or the device's? The op is kept either way. | Owner | `shift.close`, `forceCloseShift` |
| N11 | Are action paths such as `POST /shifts/{id}/close` allowed, in the form `POST /{id}/<action>`? Same question for every draft. | Team | `forceCloseShift` |

## Overlaps

- Sync push and pull: the pull entity that carries a `cash_refund` movement to its device (sync N13), the `pendingOperationCount` of the push that moves `lastSyncAt`, the quarantine count behind `quarantinedOperationCount`, the three op types, their payload schemas (`ShiftOpenPayload`, `ShiftClosePayload`, `CashMovementCreatePayload`, whose fields this draft defines) and their op codes. The op wrapper, envelope, sequence, acknowledgement, quarantine and the 429-counts-as-contact rule belong to the sync drafter. Does a device pull its own open shift after a reset or reinstall? Not covered here, sync decides.
- Sales and refunds: `TenderTotal`, the sale totals in `ShiftReport`, the `cash_refund` movement written for refunds made in the back office or on a device (the back-office shift question is N7), the refund business date (R7), `receiptNumber`, `paymentId`, `referenceNumber`.
- Tender configuration: `tenderId`, `tenderName`, `TenderKind`. The cash tender is the one with kind `cash`.
- Outlets and devices: outlet time zone, business-day cut-off, device name, `lastSyncAt` and the enrolled and revoked state.
- Staff and roles: `StaffRef` and the permission names (N5).
- Dashboard and reports: `DayCloseSummary` and `tenderTotals` overlap with owner dashboard and sales reports. The shift-closed push and the stale-device alert live in the push area (team item 24).
- Billing: the question on writes by a read-only tenant (billing N5), which `forceCloseShift` waits on. O7 is separate and the billing draft also waits on it.
- Auth: the block 11 codes for 401 and 403, session cookie and CSRF.
- Error block: the area uses block `15`. Shared cases wait on the block 10 codes.
