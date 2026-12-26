# Offline selling and sync contract draft

Release 1, built. Paths follow [conventions.md](conventions.md), "Path prefix". Error codes use block `20` (sync), for the operation envelope only: payload rules use the codes of the area that owns the payload. The shared rules (envelope, shared failures, device credential states, read-only tenant, caching) are in [conventions.md](conventions.md).

## Scope

- The cashier device syncs through a custom operation log in this API on the one VM. No PowerSync. Basis: owner decision Q15, 11 December 2026. The protocol details below are proposals from the assessments in `docs/research/sync.md` (O1.SYN).
- Two routes carry all of it. `pushOperations` uploads the device outbox as ordered, idempotent operations with a result per operation. `pullChanges` downloads reference data by a gap-free cursor. The web back office does not sync (online-only). Basis: client-needs "Sync", Q15, proposal for the route shape.
- Release 1 operation types: `sale.create`, `shift.open`, `shift.close`, `cash_movement.create`, `refund.create`, `staff_lock.report`. Catalogue edits and staff management are online-only (owner decision of 10 December 2026), so they are not operations. A till changes products, staff and settings with the routes of their areas while it is online (`conventions.md`, "Credentials and permissions"). A refund that a till makes is `refund.create`, with and without internet ("How a till refunds"). Decided by the owner on 23 and 24 December 2026 (LUM-129, LUM-289). Stock writes (goods in, adjustments, waste, counts) are not operations either: the back office makes them, and a till calls their routes, also later for a record that waited for internet. The till sends them between its pushes, in the order things happened (`stock.md`, "Records that waited"). Proposal (C13). Settled by the session on 25 December 2026 (LUM-295). Basis: Q13.
- A sale is a fact that already happened. Ingest never drops one (`docs/research/sync.md`, "Safe-build checklist", rules 1 and 2). Only an op the server cannot read (`E-200002`, `E-200003`), or one whose id or sequence it already holds with other content (`E-200004`), is quarantined and its sequence acknowledged. Every other payload problem is accepted and flagged (`SaleFlag`, sales area).
- A device sells offline for up to 7 days and then locks. The server stamps `serverTime` and `offlineLockAt` on every sync response. Basis: Q13, client-needs "Push" and "Server time", team item 5.
- A till uses one clock for every time it sends, `soldAt` and the `occurredAt` of a stock record included: the `serverTime` of its last push or pull plus the time that has passed since on its monotonic clock, as for `offlineLockAt`, because nobody can set that one. After a restart without internet it goes on with the clock of the computer plus the last difference to `serverTime`. This clock never goes back: a time before that of the last record becomes that time. So the records of a till keep their order, and their times compare with those of the back office and of other tills. With the plain clock of the computer, somebody who sets it back between a waste entry and a stock count makes the waste count twice, and a count more than 5 minutes ahead is refused (`stock.md`, "Records that waited"). Settled by the session on 25 December 2026 (LUM-295).
- Selling is blocked for a revoked device, a device past the lock and a tenant in `read_only`. Upload of sales that already happened is not blocked. Basis: Q4b (read-only blocks selling, reports stay), client-needs "Pushes from blocked devices" (assessment). Which operation each device state may call is in [conventions.md](conventions.md), "Credentials and permissions". A blocked device may push every operation type, so an open shift can be closed and pay-ins and pay-outs are kept. Proposal (O7).
- The sale payload carries the line snapshots (name, list price, modifiers with their ingredient deltas, note, discounts with reason and beneficiary, tax rate, position, line total), the price mode that applied, tax and tenders with an optional reference number. Basis: client-needs "Sale line snapshots" and "Tenders", Q8, owner decisions of 11 and 17 December 2026 on discounts. This file owns the sale as the device writes it. The sales area reads these field names and adds only server fields.
- Each tenant has one switch for whether item prices include PBJT (owner decision of 18 December 2026, selling settings). The device bills with the setting it last pulled and records the mode that applied in `SaleCreatePayload.isTaxInclusive`, also when the sale has no tax line. The server stores it as sent and never reads the current switch at ingest, so a later change of the switch does not change a sale that exists.
- The device makes the short daily order number and the receipt number. The server stores them and uses neither as a key. Basis: owner decision of 11 December 2026 (queue number), client-needs "Order and receipt numbers" (scheme is assessment).
- Quarantine is read by Lumio staff through the alert and the logs, and in their console, which shows the time and the code (`platform.md`, "Failed operations"). The content follows with support access (LUM-360, not built yet). No back-office route. Proposal (C20). One tenant can fill 64 MiB of it in 24 hours ("pushOperations", Quarantine budget).
- The `deviceId` and `tenantId` of every operation come from the device credential, never from the body. The `outletId` comes from the enrolment of the op's `createdEpoch`, never from the body and never from the credential that pushes it, so a device cannot write to another outlet and an outbox that survives a new enrolment keeps the outlet it was sold in. Proposal (C115). Ids are made on the device. Any valid UUID is accepted, and clients send v4. Proposal (C49). Instants are RFC 3339 UTC `date-time`. Money, quantities and enums follow [conventions.md](conventions.md), "Money, quantities, dates and names". Money here is a whole-rupiah integer with `format: int64`.

## Resources

### Enums

| Enum | Values and meaning |
|---|---|
| `SyncOperationType` | `sale.create` a paid sale. `shift.open` a shift opened on the device. `shift.close` a shift closed. `cash_movement.create` a cash in or out inside a shift. `refund.create` a refund the till made. `staff_lock.report` a staff PIN profile was locked on the device. |
| `SyncOperationStatus` | `applied` stored now. A problem flagged on the stored sale, refund or shift does not change the status and is listed in `flags` of the result. `duplicate` stored by an earlier push, nothing changed. `quarantined` the server cannot read the op (`E-200002`, `E-200003`) or already holds its id or sequence with other content (`E-200004`), stored aside, sequence acknowledged, never re-send except as "Restore" in "pullChanges" says. `not_processed` skipped, re-send it: an earlier sequence is missing, the sales and refunds before it used up the stock movement budget of the request, or it or an op before it must be quarantined and the quarantine budget of the tenant is spent. |
| `SyncEntityType` | Release 1 pulls `outlet`, `role` and `staff_profile` first (LUM-48), `discount` (LUM-51), `category` and `item` (LUM-53), and `modifier_group` and `modifier` (LUM-54). The other values are added to the enum and to `SyncPullChange` by the issue of their area. `outlet` the outlet pull entity, which holds the tenders the outlet accepts and the tenant's `isTaxInclusive` switch. `category` and `item` the catalogue records of `catalogue.md` (an item with its price, barcode and tax flag, never an ingredient), and `modifier_group`, `modifier` the modifier records, one row for each group and each option. `discount` a preset discount a manager created. `role` a role snapshot with its version. `staff_profile` a staff member who works in the outlet. `cash_refund` the cash-out movement of a refund in a shift of this device, with the id of the refund. Built (LUM-74). `ingredient` an ingredient that is on, pulled by `cashier-desktop` only. Built (LUM-298). `sale_refund` a refund of a sale that this device made. Built (LUM-306). A till skips an entity that it does not know, and a version of the app that knows more of them starts one full download (`cursor` null). Settled by the session on 25 December 2026 (LUM-306). |
| `SyncChangeAction` | `upsert` the record exists, its body field holds its full current state. `delete` the record is gone for this device (deleted, made unavailable, archived, or the device lost access), all body fields are null. |
| `TaxType` | `pbjt` regional restaurant tax. PPN is added later without a new enum change on existing clients. |
| `SyncDeviceStatus` | `active` the device may sync and sell. `revoked` a manager revoked it. It may push its queue, then must wipe local data. |
| `StaffLockEvent` | `timed_lock` the timed lock began. `hard_lock` the hard lock began, a manager must release it online. Counts are team item 16. |

`TenderKind`, `DiscountKind`, `DiscountScope` and `DiscountOrigin` are defined in [selling-settings.md](selling-settings.md). The subscription state is not an enum here. `SyncDeviceState` embeds `SubscriptionStatus` of the billing area.

### SyncPushRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `deviceEpoch` | string | required | 1 to 64 chars | Epoch the server issued at enrolment or reset. A stale value gets 409. |
| `clientVersion` | string | required | 1 to 39 chars | App version, for the minimum-version check, in the format and with the limit of the pull. The request names its app in the `x-lumio-app` header, as the pull does. Proposal (C83). Settled by the session on 20 December 2026 (LUM-49). |
| `operations` | array of `SyncOperation` | required | 0 to 50 items (the budget below) | Ops of an earlier enrolment first, then ascending `sequence`, contiguous within one `createdEpoch`. An empty array is a contact ping and, after an answer with `status` `revoked`, the drain confirmation of a revoked device. |
| `pendingOperationCount` | integer int32 | required | minimum 0 | How many ops stay in the outbox after this request, plus the stock records that wait in the same queue (`stock.md`, "Records that waited"). 0 means that nothing waits to be sent. The empty batch before a ping says 1 although nothing waits ("Device writes"). The server keeps `lastSyncAt` of the device as the time of the last push that sent 0 and had no `not_processed` result. Proposal. Settled by the session on 20 December 2026 (LUM-49) and on 21 December 2026 (LUM-58), see "Device writes". |

### SyncOperation

One flat schema for every operation type, with no `oneOf`, because the Kotlin generator does not support it (client-needs "OpenAPI shape"). Proposal (C84). The server reads an unknown `type` leniently and answers it with a per-operation `quarantined` result, not a 400 for the whole batch.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | unique per tenant | Op id made on the device. First idempotency key. |
| `createdEpoch` | string | required | 1 to 64 chars | The `deviceEpoch` the op was created under, as the enrolment issued it. It never changes, also when the op is pushed under a later epoch. The server takes the outlet of the op from the enrolment of this epoch. Proposal (C115). |
| `sequence` | integer int64 | required | minimum 1 | Counter per device and `createdEpoch`, gap-free, assigned when the op is queued, never reused. Second idempotency key with the device and `createdEpoch`. |
| `type` | `SyncOperationType` | required | | Says which payload field below is filled. |
| `version` | integer int32 | required | minimum 1 | Payload version. Release 1 is 1. The server keeps accepting older versions. |
| `createdAt` | date-time | required | | Device clock when queued. Informational. The server also stores `receivedAt` and never trusts this for ordering. |
| `saleCreate` | `SaleCreatePayload` | nullable | filled only when `type` is `sale.create` | Sale. |
| `shiftOpen` | `ShiftOpenPayload` | nullable | filled only when `type` is `shift.open` | Shift opened. |
| `shiftClose` | `ShiftClosePayload` | nullable | filled only when `type` is `shift.close` | Shift closed. |
| `cashMovementCreate` | `CashMovementCreatePayload` | nullable | filled only when `type` is `cash_movement.create` | Pay-in or pay-out. |
| `refundCreate` | `RefundCreatePayload` | nullable | filled only when `type` is `refund.create` | Refund. |
| `staffLockReport` | `StaffLockReportPayload` | nullable | filled only when `type` is `staff_lock.report` | Profile lock. |

Exactly one payload field is non-null, the one that matches `type`. A mismatch is a `quarantined` result with `E-200003`.

How strictly the server reads an op (Settled by the session on 20 December 2026 (LUM-49)): only what says where an op belongs fails the whole request with `invalid_body`, and the field names the cause, such as `operations.3.sequence`. That is an op that is not a JSON object, an `id` that is not a UUID in lowercase hyphenated form (so the result echoes the text that was sent), a `sequence` below 1, a `createdEpoch` that is not 1 to 64 characters without control characters, an `id` repeated in the batch, sequences that do not strictly ascend within one `createdEpoch` (two spellings of one epoch UUID are one epoch), more than 50 ops, and a negative `pendingOperationCount`. Everything else is read per op and fails that op alone: `type`, `version`, `createdAt` and the payload fields. A request that is refused whole would hold the outbox of the device for good. An unknown field of an op or of a payload is ignored, and it still changes the hash of the op.

`ShiftOpenPayload`, `ShiftClosePayload` and `CashMovementCreatePayload` are defined in [shifts-till-close.md](shifts-till-close.md). The device sends no field that file does not define.

### SaleCreatePayload

The sale totals the device sends (`itemsAmount`, `discountAmount`, `taxAmount`, `totalAmount`, `changeAmount` and the line `netAmount`) are kept so the server can compare them with its own sum and flag `totals_mismatch`. The calculation order is in [selling-settings.md](selling-settings.md), "Bill calculation order".

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | unique per tenant | Sale id. |
| `shiftId` | uuid | required | a shift opened by `shift.open` on this device | Shift the sale belongs to. |
| `staffId` | uuid | required | a staff member of the tenant | Who rang the sale. |
| `soldAt` | date-time | required | | Instant of payment by the clock of the till ("Scope"). The server derives the business date from it in the outlet zone and cut-off, once at ingest. |
| `orderNumber` | string | required | 1 to 16 chars | Short daily number such as `A-017`, a device letter plus the device's own daily sequence. Display only, not unique. |
| `receiptNumber` | string | required | 1 to 32 chars | Unique per device, made of a front part, the `deviceLetter` of the till and a counter of the till that a new enrolment does not restart, such as `FUTURA-A-000001`. The front part is `receiptPrefix` of the outlet, and the till makes it when that is null (`outlets.md`, "updateOutlet", LUM-394). When it can repeat in an outlet: `devices.md`, "enrolDevice". |
| `orderNote` | string | nullable | max 500 | Free text for the whole order. |
| `lines` | array of `SaleLine` | required | 1 to 200 items | Sold lines. |
| `isTaxInclusive` | boolean | required | | The price mode the device billed with: true when item prices already contained PBJT, false when PBJT was added on top. A copy of the tenant switch `isTaxInclusive` at the time of sale, set also when `taxes` is empty. Decided: owner, 18 December 2026. It never changes after the sale. |
| `taxes` | array of `SaleTax` | required | 0 to 4 items | Tax for the bill, rounded per bill. Empty when the outlet charges none. |
| `itemsAmount` | integer int64 | required | minimum 0 | Sum of `lineAmount`. |
| `discountAmount` | integer int64 | required | minimum 0 | Sum of every line's discount allocation. |
| `taxAmount` | integer int64 | required | minimum 0 | Sum of `taxes[].amount`. |
| `totalAmount` | integer int64 | required | minimum 0 | What the customer owes. There is no cash rounding field in release 1. Proposal (Q21). |
| `tenders` | array of `SaleTender` | required | 0 to 5 items, empty exactly when `totalAmount` is 0 | How it was paid. More than one is a split payment (Proposal, C29). A bill discounted to zero has no tender, because discounts have no ceiling (decision of 17 December 2026). |
| `changeAmount` | integer int64 | required | minimum 0 | Cash change handed back. |

### SaleLine

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Line id. |
| `position` | integer int32 | required | minimum 1, unique in the sale | Order of the line on the receipt. |
| `itemId` | uuid | required | an item of the tenant | Catalogue item. The catalogue archives and never deletes, so the id always resolves. |
| `itemName` | string | required | 1 to 120 | Name at the time of sale. |
| `barcode` | string | nullable | max 64 | Barcode scanned or on the item. |
| `recipeVersionId` | uuid | nullable | | Recipe version the device held. Null for an item with no recipe. Stock deduction is owned by the stock area. |
| `quantity` | integer int32 | required | minimum 1 | Units sold, a whole number. Weighed items are not in release 1 (C19). |
| `listUnitPrice` | integer int64 | required | minimum 0 | Catalogue price at the time of sale, or the price typed for an `open_price` item, charged before discounts and modifiers. There is one price per item (11 December 2026 decision). On a line with `isPassThrough` true, the amount the customer named. |
| `modifiers` | array of `SaleLineModifier` | required | 0 to 1000 items | Chosen modifiers. 1000 is the most an item can offer: 20 groups of 50 options. Settled by the session on 25 December 2026 (LUM-117). |
| `note` | string | nullable | max 200 | Line note. |
| `taxRatePercent` | string decimal | nullable | `^[0-9]{1,2}(\.[0-9]{1,2})?$` | Tax rate snapshot for the line. Null, and the line's tax is 0, when the item's `isTaxed` was false at the time of sale (decided 18 December 2026), so the line keeps its own answer if the flag changes later. |
| `lineAmount` | integer int64 | required | minimum 0 | (`listUnitPrice` plus the modifier `priceDelta` values) times `quantity`, before discounts. A unit price below 0 counts as 0. Settled by the session on 23 December 2026 (LUM-123). Rounded half up per bill. Proposal (conventions.md, "Money, quantities, dates and names"). |
| `discounts` | array of `SaleLineDiscount` | required | 0 to 5 items | Discount allocations on this line. |
| `netAmount` | integer int64 | required | minimum 0 | `lineAmount` minus the discount allocations. |
| `totalAmount` | integer int64 | required | minimum 0 | Amount charged for this line: `netAmount` plus the line's share of tax when the sale's `isTaxInclusive` is false, and equal to `netAmount` when it is true. A line with `taxRatePercent` null has no tax share, so its `totalAmount` equals `netAmount` in both modes. The sales area prorates refunds from it. |
| `isPassThrough` | boolean | optional, nullable | | True for money that the shop only hands on, such as the amount of a top-up. Null or absent means false. See "Money that only passes through". |

Split across lines. Discounts apply one after another, line discounts first, then order discounts, each in the order of `discounts`. Each is worked out on what the earlier ones left and is never more than that. An order discount is split across all lines in proportion to what the earlier discounts left on each line by the largest remainder: each line gets the floor of its exact share, and the leftover rupiah go one each to the lines with the largest fractional parts, ties to the lowest `position`. A line with `isPassThrough` true is neither in the amount that an order discount is worked out on nor in the split. Goods of 3500, a fee of 2500 and a marked line of 100000 under an order discount of 10 percent give a discount of 600. A share is never negative and never above its line, so a free line takes none. The tax of the bill is split the same way across the taxed lines, in proportion to each taxed line's `netAmount`. Proposal (C97). Settled by the session on 21 December 2026 (LUM-59). The first rule of the draft, half up with the highest `position` taking the remainder, could leave a negative remainder: lines of 1500, 1500 and a free item under an order discount of 1001 give shares of 501 and 501, and the free line would take -1. The order of the discounts and the weights by what is left are settled by the session on 23 December 2026 (LUM-119).

The till sends no cost. The server stamps the cost on the line when it stores the sale (stock.md, "Cost of a unit").

#### Money that only passes through

A service is an item with the `saleKind` `pass_through` or `cash_withdrawal` ([catalogue.md](catalogue.md)). Only its fee is sales, and the reports show the money that the shop hands on apart. Decided by the owner on 23 December 2026 (LUM-129). How the till sends it is settled by the session on 23 December 2026 (LUM-139):

- The till sends two lines of the item: the amount with `isPassThrough` true, and directly after it the fee. The `listUnitPrice` of the fee line is the fee before any discount: the `price` of the item, or what the cashier typed (owner decision of 24 December 2026, LUM-288). It sends the fee line also when the fee is 0, so the `quantity` of the fee lines counts every service. The payments cover both lines.
- The amount line has no tax rate and no discount, and an order discount leaves it out ("Split across lines"). A discount may lower the fee.
- A sale has one receipt number and one order number. The receipt prints the amount and the fee. The lines of a service are not on the order ticket, and a sale of services alone prints none.
- For a cash withdrawal (tarik tunai) the payments that are not cash cover at least the amount. The `pay_out` of the amount ([shifts-till-close.md](shifts-till-close.md), "Ingest rules") has the note `Tarik tunai <receipt number>` and needs `shifts.cash-movement`, which the Cashier template holds.
- The server checks only that a marked line has no tax rate and no discount.
- The API is deployed before any till sends the mark. `v0.1.0` ignores it and counts the whole amount as sales for good.

| Service | Lines | Payment | Second operation |
|---|---|---|---|
| Top-up of 100000, fee 2500 | 100000 marked, 2500 | cash 102500 | none |
| Cash deposit (setor tunai) of 100000, fee 5000 | 100000 marked, 5000 | cash 105000 | none |
| Cash withdrawal (tarik tunai) of 100000, fee 5000 | 100000 marked, 5000 | transfer or QRIS 105000 with the reference number | `cash_movement.create` with `pay_out` 100000 |

The top-up of the table, paid with 105000 in cash, without the ids of the lines and the payment:

```json
{
  "lines": [
    {"position": 1, "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f51", "itemName": "Top-up DANA", "quantity": 1,
     "listUnitPrice": 100000, "modifiers": [], "taxRatePercent": null, "lineAmount": 100000, "discounts": [],
     "netAmount": 100000, "totalAmount": 100000, "isPassThrough": true},
    {"position": 2, "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f51", "itemName": "Top-up DANA", "quantity": 1,
     "listUnitPrice": 2500, "modifiers": [], "taxRatePercent": null, "lineAmount": 2500, "discounts": [],
     "netAmount": 2500, "totalAmount": 2500}
  ],
  "taxes": [], "itemsAmount": 102500, "discountAmount": 0, "taxAmount": 0, "totalAmount": 102500,
  "tenders": [{"kind": "cash", "amount": 102500, "tenderedAmount": 105000}], "changeAmount": 2500
}
```

### SaleLineModifier

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `modifierId` | uuid | required | | Catalogue modifier. The catalogue archives and never deletes, so the id always resolves. |
| `modifierGroupId` | uuid | required | | Its group. |
| `name` | string | required | 1 to 120 | Name at the time of sale. |
| `priceDelta` | integer int64 | required | may be negative | Price change per unit of the line. A drink size is a modifier with a price delta. Proposal (O4). |
| `ingredientDeltas` | array of `IngredientQuantity` | required | 0 to 20 items | Copy of the ingredient deltas of the option, as the device held them at the sale, so a late sync does not use changed deltas. A negative `quantity` removes an ingredient. Empty means no stock effect. Stock reads these, never the current catalogue. Proposal (C62). |

### SaleLineDiscount

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `applicationId` | uuid | required | | Shared by every line that carries a share of one order discount. For a line discount it is unique to it. |
| `discountId` | uuid | nullable | | The preset a manager created. Null for a manual discount. |
| `name` | string | required | 1 to 120 | Name at the time of sale. |
| `kind` | `percent` or `amount` | required | | How it was computed. The free units of a `buy_get` discount are an `amount` (`selling-settings.md`, "Discount"). |
| `scope` | `DiscountScope` | required | | Line or order. |
| `origin` | `DiscountOrigin` | required | | Preset or manual. A manual discount needs the permission `sales.manual-discount` (name is a proposal, roles PRD LUM-A-32), which the Cashier role lacks. The device enforces it offline. |
| `percent` | string decimal | nullable | `^[0-9]{1,3}(\.[0-9]{1,2})?$` | Percent when `kind` is `percent`. |
| `amount` | integer int64 | required | minimum 0 | Rupiah allocated to this line: what the discount really takes off, never more than what is left of the line. A voucher of 10000 on a line of 8000 sends 8000. |
| `reason` | string | nullable | max 200 | Reason text. |
| `beneficiaryStaffId` | uuid | nullable | | Staff member who gets an employee discount. The discount is one a manager created, with the staff member picked as beneficiary by someone whose role allows it. Proposal (O6). |

### SaleTax

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `taxType` | `TaxType` | required | | Kind of tax. |
| `ratePercent` | string decimal | required | `^[0-9]{1,2}(\.[0-9]{1,2})?$` | Rate used: the tenant rate or the outlet override (decision of 17 December 2026). |
| `baseAmount` | integer int64 | required | minimum 0 | Amount the tax is computed on, after discounts. When the sale's `isTaxInclusive` is true it is the amount after discounts less the tax. |
| `amount` | integer int64 | required | minimum 0 | Tax for the bill. |

### SaleTender

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Payment row id. |
| `tenderId` | uuid | required | a tender of the tenant | The configured tender. |
| `kind` | `TenderKind` | required | | Kind at the time of sale. |
| `name` | string | required | 1 to 60 | Tender name at the time of sale. |
| `amount` | integer int64 | required | minimum 1 | Amount applied to the bill. |
| `tenderedAmount` | integer int64 | nullable | minimum `amount` | Cash handed over. Null for non-cash. |
| `referenceNumber` | string | nullable | max 64 | Optional number the cashier types for a non-cash tender, used to match it at till close. |

The fee per payment exists on the server row, is zero in release 1 and is not in the payload.

#### How the server reads a sale

The "Constraints" columns above say what a till is meant to send. The server enforces only what it needs to store the sale, and keeps every other value as sent. Settled by the session on 21 December 2026 (LUM-59).

- Quarantined with `E-200003`, field `saleCreate.<path>` such as `saleCreate.lines.3.modifiers.0.ingredientDeltas.1.quantity`: a payload that is not an object of the type, a missing field, a wrong JSON type, an unknown enum value, or a number that is not an integer of its size (field `saleCreate`); an id that is not a lowercase hyphenated uuid; a `soldAt` that is not a UTC instant or is in year 9999, whose business date would be in year 10000; an amount beyond 10000000000000 either way; a rate, a percent or an ingredient quantity outside its pattern; a text with a NUL or over 1000 characters, and a `receiptNumber` over 64, because it is indexed; empty `lines`, or more than 200 `lines`, 1000 `modifiers` of a line, 20 `ingredientDeltas`, 5 `discounts`, 4 `taxes` or 5 `tenders`; a line id or a payment id that the sale repeats (the second one). A date that does not exist, such as 30 February, and a value too big to store (SQLSTATE 54000) are refused by the database and are `E-200003` at `_root`, so no stored-size limit can hold an outbox. An enum value of a newer till is refused too, so such a change ships on the server first or bumps the payload version.
- Stored as sent, and flagged `totals_mismatch` where it breaks the arithmetic below: negative amounts, a payment of 0, a quantity of 0 or below, empty or blank texts, control characters other than NUL, repeated positions, and ids of a discount, a modifier, a recipe version or a beneficiary that the server does not hold. The tables hold no key that such a value could fail, so a catalogue that moved on never loses a sale.
- Idempotent by sale id: the same id from the same till with the same content under another operation id is `applied`, with no flags, and writes nothing. Other content, or the same content from another till, is `E-200004`. The content is the hash of the payload as sent, nulls and number forms included, so a till must resend the stored operation unchanged. Two tenants may use one id. Two tills that race on one id, such as a cloned outbox, make one wait for the batch of the other, and it can time out and retry with nothing lost.
- The outlet is that of the enrolment named by `createdEpoch`, and `businessDate` is worked out once from `soldAt` in the zone and with the cut-off the outlet had at that instant.
- Cash: the `amount` of the payments whose `kind` in the payload is `cash` is added to `cashSales` of the shift, never `tenderedAmount` or `changeAmount`. The kind is the one the till wrote, not that of the tender it names today. The shift side, including a closed shift, a shift of another till and a shift that is not there yet, is in [shifts-till-close.md](shifts-till-close.md), "Ingest rules".
- `totals_mismatch` (`E-400013`) is set when an identity fails, in exact integer arithmetic with no tolerance, because the split gives each line a whole share (C97). Per line: `quantity` at least 1, no negative amount, `lineAmount` is (`listUnitPrice` plus the `priceDelta` values, and 0 when that is below 0) times `quantity`, `netAmount` is `lineAmount` less its discounts, and `totalAmount` equals `netAmount` when the sale is tax inclusive or the line has no rate, and is at least `netAmount` otherwise. A line with `isPassThrough` true has no tax rate and no discount. Per sale: `itemsAmount` is the sum of `lineAmount`, `discountAmount` the sum of every discount, `taxAmount` the sum of the taxes, `totalAmount` is `itemsAmount` less `discountAmount` plus `taxAmount` when the tax is on top and the sum of the line `totalAmount`, and no sale amount is negative. Payments: every `amount` is at least 1, their sum is `totalAmount`, there are none exactly when `totalAmount` is 0, `tenderedAmount` is null for a non-cash kind and at least `amount` otherwise, and `changeAmount` is the sum of `tenderedAmount` less `amount`. Tax base: with one tax entry, `baseAmount` is the `netAmount` of the taxed lines, less `taxAmount` when the sale is tax inclusive. A tax or a percent is never worked out again, because a till may round in its own way.
- Other flags: an archived item, an inactive tender and a deactivated staff member are known. `receipt_number_reused` (`E-400012`) flags the later of two sales of one till that share a receipt number, whatever the epoch, and a sale earlier in the same push counts. `staff_lacked_permission` is set when the role the profile holds at ingest lacks `sales.sell`, or lacks `sales.manual-discount` while a discount has `origin` `manual`. The Owner role holds both. The server does not check `sales.manual-price`: a line does not say that its price was typed. `clock_out_of_range` uses the window of the shift ops.
- Stock: a new sale takes its goods out of stock in the same transaction and stamps the cost of each line, and stock never refuses it ([stock.md](stock.md), "Sale deduction at payment"). Only a deduction or a line cost beyond what the ledger holds is flagged, `totals_mismatch` with `E-400014`. A repeat of a sale deducts nothing. Settled by the session on 21 December 2026 (LUM-60). A line with `isPassThrough` true takes no stock out and has no cost. Settled by the session on 23 December 2026 (LUM-139).
- Each new sale writes one audit entry, action `sale.create`, with the shift id, the receipt number, the total and the flags. The sale row is immutable and holds every line.

### RefundCreatePayload

A refund that the till made. Version 1. Settled by the session on 23 December 2026 (LUM-140). A text that is too long is cut, because it must not cost the refund. Settled by the session on 23 December 2026 (LUM-155).

| Field | Type | Required | Quarantined when | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | not a lowercase hyphenated UUID | Refund id, made by the till. A till that called `createRefund` uses the same one. |
| `saleId`, `shiftId`, `staffId`, `tenderId` | uuid | required | as `id` | The sale, the open shift of the till, who refunded, the tender paid back by. |
| `refundedAt` | date-time | required | not a UTC instant with a final `Z`, or in year 9999 | The till clock when the money was paid back. |
| `reason` | `RefundReason` | required | unknown value | Reason. `other` needs no note here. |
| `note` | string | nullable | a NUL | An empty text is read as null. Over 500 characters it is cut. |
| `kind` | `TenderKind` | required | unknown value | The kind the till knew. It alone decides whether cash left the drawer. The till copies it from the tender. The server does not compare the two, as for a payment of a sale, and the tender totals go by `tenderId`. |
| `referenceNumber` | string | nullable | a NUL | An empty text is read as null. Over 64 characters it is cut. |
| `lines` | array of `RefundCreatePayloadLine` | required | empty, or over 200 | Lines refunded. The sum of their amounts is the total. |

`RefundCreatePayloadLine`:

| Field | Type | Required | Quarantined when | Meaning |
|---|---|---|---|---|
| `saleLineId` | uuid | required | as `id` | Line of the sale. |
| `quantity` | integer int32 | required | not an int32 | Units taken back, 1 or more. |
| `amount` | integer int64 | required | below 0, or above 10000000000000 | Rupiah paid back for the line. |
| `stockAction` | `StockAction` | required | unknown value | Stock effect of the line. |

Quarantined is `E-200003` with the field, such as `refundCreate.lines.0.amount`. A missing field, a wrong type or an unknown enum value names `refundCreate`. A date that does not exist is `E-200003` on `_root`.

#### How a till refunds

Settled by the session on 23 December 2026 (LUM-140 and LUM-155), and changed on 24 December 2026 (LUM-289):

1. The staff member who is signed in refunds, if their pulled role holds `sales.refund`. The till asks for no PIN and no approval, on Android too. Decided by the owner on 24 December 2026 (LUM-289).
2. With internet the till pushes its outbox, so the sale and the shift are on the server, and then reads `getSale`. It refunds at most what the answer shows as left, and nothing when nothing is left.
3. It pays, records the refund and queues `refund.create`, in one local transaction, with and without internet.
4. Without that answer it refunds only a sale of its own outlet that it made itself under its current `deviceId`, whose lines it holds and whose `soldAt` is less than 14 times 24 hours ago, because the server tells it of refunds of no other sale. It refunds only up to what is left by its own record and the `sale_refund` changes it pulled, each refund counted once by `id`. Settled by the session on 25 December 2026 (LUM-306). The till is without that answer when the push or `getSale` times out or gets a 429 or a 5xx, and after a 404, when the server does not hold the sale yet. After a 401 the till refreshes its token and asks again. After a 403 `E-170005` it is revoked and refunds nothing.
5. It names its open shift, whatever the tender.
6. It works the amounts out by the rule of `RefundLineCreate` ([sales-refunds.md](sales-refunds.md)).
7. It counts the cash once: its own record and the `cash_refund` change of a pull have the same id, the id of the refund. When the amounts differ, the pulled one is right.
8. Refunds lock with selling: not past `offlineLockAt`, and not while `deviceSellingAllowed` is false.
9. A `refund.create` that answers `unknown_reference` is queued again once a day as a new op: a new op `id`, the same `createdEpoch` with its next `sequence`, the same refund id and values. A `duplicate` has no flags and says nothing about the reference, so the refund is queued again after it too. This stops when an `applied` answer has no `unknown_reference`, or when the 14 days for which a till keeps an op end. A repeat counts nothing twice. The refund can arrive before its sale, for example after a restore when the sale is on another till.
10. A `sale_refund` that it pulls shows on the receipt of the sale on the till, also when no cash left its drawer. Settled by the session on 25 December 2026 (LUM-306).

When two tills, or a till and the web back office, refund the same goods in between, the second refund of a till is stored and flagged, never stopped ("How the server takes a refund").

What is lost without a PIN: a cashier can refund a real sale in cash and keep the money. What stays is the trace: the person, the till, the time and the reason.

`createRefund` from a device still takes `staffId` and `staffPin`, and a till does not need it any more. A later change lets a till sign for its person instead of a PIN (LUM-288). A till that does call it checks first that it has a sale and a shift on the server, stores the refund id, the values and the amounts, and then calls. An answer from 400 to 499 is a no: nothing is paid and nothing is queued. Two are not: after a 429 it waits, after a 401 it refreshes its token, and it sends the same call again. A 429 with a `Retry-After` of more than a minute counts as no answer (settled by the session on 24 December 2026, LUM-249). After a 200 or 201, and when no answer or a 5xx came, it pays and queues `refund.create` with the same refund id and values, and after a 200 or 201 takes the amounts of the answer. When the app stops before it has stored the answer, that counts as no answer: after the restart it goes on with the stored refund before it starts another.

#### How the server takes a refund

The customer has the money already, so a readable refund is never refused for a business rule, and the cash that left the drawer always counts in the shift. Settled by the session on 23 December 2026 (LUM-140):

| Case | Refund stored | Cash of the shift | Sale line and stock | Flag in the result |
|---|---|---|---|---|
| All fits | yes | minus the amount | follow | none |
| Units refunded elsewhere before | yes, as the till sent it | minus the full amount | only the units that were left | `quantity_exceeded` |
| Amount off the rule | yes, with the amount of the till | minus that amount | by units | `totals_mismatch` |
| Sale unknown or of another outlet, a line that does not fit, tender or staff member unknown | no | minus the amount | nothing | `unknown_reference` |
| The same again, still not storable | no | nothing again | nothing | `unknown_reference` |
| The same again, storable now | yes | nothing again | follow | none, and a closed shift gets `ops_after_close` |
| Shift unknown | yes | the movement is kept, and `shift.open` starts with it | follow | `unknown_reference` |
| Shift of another till | yes | minus, in the shift named | follow | `unknown_reference` |
| Shift closed, also by `forceCloseShift` | yes | minus | follow | none, the shift gets `ops_after_close` |
| Role lacks `sales.refund` now | yes | minus | follow | `staff_lacked_permission` |
| `refundedAt` over 5 minutes ahead or 7 days back | yes | minus | follow | `clock_out_of_range` |
| Tender off or not accepted now, staff member deactivated, item archived, `other` without a note | yes | minus | follow | none |
| The same refund by `createRefund` and by the push, in any order | one | once | once | none |
| Till revoked or past the 7 days, tenant `read_only` | as above | as above | as above | as above |
| Total 0 | yes | no movement | follow | none |

- A tender that is not cash never moves cash.
- Repeat: a refund id the server holds with the same values is `applied` with no flags and writes nothing. Other values are `E-200004`. The values are those of the hash of `createRefund` from a device, so `amount`, `kind` and `refundedAt` are not compared. While the server cannot store the refund, only its cash is compared: another cash amount, or the same cash in another shift, is `E-200004`. Settled by the session on 23 December 2026 (LUM-155).
- A line does not fit when it is not on the sale, is named twice or has a `quantity` below 1.
- Units: `left` is what is left on the line and `counted` the smaller of `quantity` and `left`. The sale line, the stock, the tax and the cost take `counted`, at the amount that `RefundLineCreate` gives for it. The refund keeps the `quantity` and `amount` of the till. The tax of a line is never above its amount. A stored refund always moves the status of the sale, also when no unit was left to take back.
- `totals_mismatch` is set when an `amount` differs by more than 1 rupiah from the line total times `quantity` over the units sold, rounded half up. A till that did not know of another refund is at most 1 rupiah off, so it is not flagged. It is also set when the stock is beyond what the ledger holds, and then the refund moves no stock.
- Only the cash counts when the refund cannot be stored: the movement is written, the operation is kept, and the shift gets `unknown_reference`, with `ops_after_close`, `staff_lacked_permission` and `clock_out_of_range` when they apply. The result lists the same flags. An unknown staff member has the reason `E-150012`.
- The business date is that of `refundedAt`, so a late refund changes a past day, as a late sale does.
- The audit entry `refund.create` names the staff member and the device, with the flags. When only the cash counts, it has the payload and `applied` false. A repeat that changes nothing writes none.
- The server cannot prove who refunded offline. A stolen device token can book a refund as it can book a pay-out, and the audit entry names the device.
- A quarantined refund counts nowhere, as every quarantined op.

### StaffLockReportPayload

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Event id. |
| `staffId` | uuid | required | | Locked profile. |
| `event` | `StaffLockEvent` | required | | `timed_lock` or `hard_lock`. |
| `failedAttempts` | integer int32 | required | 1 to 10 | Wrong PINs counted on this device. |
| `occurredAt` | date-time | required | | Device instant. |

On a `hard_lock` the server locks the profile under the conditions of `staff.md`, "Wrong PINs and locks". Settled by the session on 20 December 2026 (LUM-49):

- The payload is checked before the op is applied, and a payload that fails is `E-200003`. The field is `staffLockReport.<field>` for an `id` or `staffId` that is not a UUID in lowercase hyphenated form, a `failedAttempts` outside 1 to 10, or an `occurredAt` that is not a UTC instant in the form `2026-12-20T09:00:00.000Z` or is in year 9999. The field is `staffLockReport` for a payload that is not a JSON object, or that has a missing field, a field of the wrong type or an unknown `event`. An `occurredAt` that has the form but is no date, such as month 13, is `E-200003` too, because the database refuses it inside the savepoint of the op.
- The lock is one conditional update. It changes the profile only when the device is not revoked, the profile is active and works in the outlet of the op's `createdEpoch` (or in all outlets), it is not locked yet, it has a PIN, and `occurredAt` is not earlier than the time that PIN was set. A report that changes nothing is still `applied`.
- Every report, a `timed_lock` too, writes the audit entry `staff.lock` for the profile, with the device as the only actor, no `before`, and `after` `{"event": "hard_lock" or "timed_lock", "applied": true or false}`. The entry never holds a PIN, a verifier or the payload.
- The profiles that a batch locked, and after them the refunds of sales that another till made, are stamped for the pull as the last statements of the transaction, once, in the order of their ids, after every other read and write. A batch with neither never takes the change counter of the tenant.
- `occurredAt` is the clock of the till. A clock that runs ahead can make a report from before a `setStaffPin` look newer and lock the profile again, and the contract accepts that (C127).

### SyncPushResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `results` | array of `SyncOperationResult` | required | one per request op, same order | Outcome of each op. |
| `lastAckedSequence` | integer int64 | required | minimum 0 | Highest sequence the server holds as processed (applied, duplicate or quarantined) for the `createdEpoch` of the last op of the request, or for the request `deviceEpoch` when the request holds no op. |
| `serverTime` | date-time | required | | Server clock at the time of the answer. The till corrects its own clock by it ("Scope"). |
| `deviceState` | `SyncDeviceState` | required | | State the device must obey. |

### SyncOperationResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Op id echoed. |
| `sequence` | integer int64 | required | | Sequence echoed. |
| `status` | `SyncOperationStatus` | required | | See the enum. On `applied` and `duplicate` the device takes the op out of its outbox and keeps a copy for 14 days. It parks a `quarantined` op the same way and keeps it at least as long. When an app update can send a parked `E-200002` or `E-200003` op correctly, the till queues it as a new op with a new `id`, the same `createdEpoch` with the next `sequence` of that epoch, and the same sale, shift, movement or refund id. Not so for `E-200003` on `createdEpoch`. Settled by the session on 23 December 2026 (LUM-126). It keeps a `not_processed` op in the outbox and sends it again. See "Restore" in "pullChanges". |
| `flags` | array of `SyncOperationFlag` | required | one string enum of 9 values (C117). Empty when none | Flags the server set on the stored record. The op is `applied`. The reason code behind a flag stays on the server record. Proposal (C117). It is `[]` for `staff_lock.report`, for an op that changed nothing, except a `refund.create` that the server still cannot store, and for a `duplicate`, a `quarantined` and a `not_processed` result. Settled by the session on 20 and 21 December 2026 (LUM-49, LUM-56 and LUM-59). |
| `errors` | array of `SyncOperationError` | required | empty unless `quarantined` or `not_processed` | Why the op was not applied. |

### SyncOperationError

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `field` | string | required | | Dot path inside the op such as `saleCreate.lines.0.quantity`, or `_root`. `type` or `version` for `E-200002`, `createdEpoch` for an epoch that is no enrolment of the device. |
| `code` | string | required | `^E-[0-9]{6}$` | Stable code, `E-<dd><nnnn>`: `E-200002` to `E-200005` of this area. Used only for an op that was not applied. |
| `message` | string | required | | English text for developers. |

### SyncDeviceState

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `SyncDeviceStatus` | required | | `revoked` means: finish pushing, then wipe local data. |
| `subscription` | `SubscriptionStatus` | required | | Embedded as the billing area defines it, with its own `sellingAllowed`. No price and no payment link. |
| `deviceSellingAllowed` | boolean | required | | False when the device is revoked or `subscription.sellingAllowed` is false. |
| `offlineLockAt` | date-time | required | | `lastContactAt` plus 7 days, a plain value. The device locks selling and the recording of stock at this instant on its monotonic clock, not on its wall clock. Proposal (C60). |
| `minClientVersion` | string | required | | Lowest app version the server asks for, as it is configured, `0` when none is. One value for each cashier app, from `LUMIO_MIN_VERSION_CASHIER_ANDROID` and `LUMIO_MIN_VERSION_CASHIER_DESKTOP`, chosen by the `x-lumio-app` header of the call. The owner app holds no device credential, so it gets none. A version is 1 to 4 numbers of up to 9 digits separated by dots, such as `1.4.2`, compared number by number, and a missing number is 0. Proposal (C83). Settled by the session on 20 December 2026 (LUM-48). |
| `updateRequired` | boolean | required | | True when `clientVersion` is below `minClientVersion`. Sync still works. `updateRequired` never blocks selling: `deviceSellingAllowed` ignores it. |

### SyncPullRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `deviceEpoch` | string | required | 1 to 64 chars | As in the push. It is the `deviceEpoch` that `enrolDevice` returned, compared as text with the enrolment of the credential. A value that is not that text, of any spelling, is `E-200001`, never `invalid_body`. Settled by the session on 20 December 2026 (LUM-48). |
| `clientVersion` | string | required | 1 to 39 chars | As in the push. It must be a version in the format of `minClientVersion`, else `invalid_body` on `clientVersion`. Settled by the session on 20 December 2026 (LUM-48). |
| `cursor` | string | nullable | opaque, max 512 | The `nextCursor` of the last page stored. Null for the first sync. A cursor the server does not accept is not an error: it starts a full download (see Rules). |
| `limit` | integer int32 | optional | 1 to 500, default 200 (proposal) | Max changes per page. |

### SyncPullResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `reset` | boolean | required | | True when this page starts a full download, which replaces the device's reference data ("Full download" in "pullChanges"). Sent for a null cursor, a cursor older than the tombstone horizon (30 days), an unknown or malformed cursor, and a server restore. The device then also puts kept ops and stock records back into its outbox, see "Restore" in "pullChanges". |
| `changes` | array of `SyncPullChange` | required | 0 to `limit` | Latest state per record changed after the cursor. |
| `nextCursor` | string | required | opaque | Store it in the same local transaction as `changes`. |
| `hasMore` | boolean | required | | True when another page follows. Keep pulling until false. |
| `serverTime` | date-time | required | | As in the push. |
| `deviceState` | `SyncDeviceState` | required | | As in the push. |

`nextCursor` and `hasMore` sit in `result`, not in `meta`, because the page also carries `reset` and `deviceState`. The pull is not a list and keeps its cursor in `result` (item 20).

### SyncPullChange

One flat schema, with no `oneOf` (C84).

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `entity` | `SyncEntityType` | required | | Says which body field below is filled. |
| `action` | `SyncChangeAction` | required | | Upsert or delete. |
| `id` | uuid | required | | Record id. |
| `version` | integer int64 | required | minimum 0 | Per-tenant change counter value that stamped this record. Increases with every write. In the pages of a full download every record has the version the download was fixed at, which is 0 for a tenant that never wrote. A device only stores it. Settled by the session on 20 December 2026 (LUM-48). |
| `outlet` | `DeviceOutletConfig` | nullable | filled when `entity` is `outlet` and `action` is `upsert` | Outlet pull entity, with the fields of `outlets.md`, "DeviceOutletConfig, fields of this area". |
| `category` | `Category` of the catalogue area | nullable | filled when `entity` is `category` and `action` is `upsert` | Category, with `id`, `name`, `sortOrder`, `isActive`, `createdAt` and `updatedAt`. Built (LUM-53). |
| `item` | `DeviceItem` of the catalogue area | nullable | filled when `entity` is `item` and `action` is `upsert` | Item, with `id`, `name`, `categoryId`, `barcode`, `price`, `unit`, `isStocked`, `isTaxed`, `saleKind`, `isActive`, `modifierGroupIds` (display order, an archived group included, so a till skips an id it does not hold) `currentRecipeVersionId` and `thumbnails`, a flat array of `PhotoThumbnail` (`width`, `height`, `url`) that is always present: empty without a photo, until the thumbnails are made, for a failed photo, and when the API has no photo storage. Built (LUM-53, LUM-54, LUM-55). For `cashier-desktop` also `costAmount` (the typed cost, null when unknown) and `recipeLines` (the lines of `currentRecipeVersionId`, `[]` without a recipe). Both are absent for `cashier-android` (LUM-298). |
| `modifierGroup` | `DeviceModifierGroup` of the catalogue area | nullable | filled when `entity` is `modifier_group` and `action` is `upsert` | Modifier group, with `id`, `name`, `minChoices`, `maxChoices` and `isActive`. Built (LUM-54). |
| `modifier` | `DeviceModifier` of the catalogue area | nullable | filled when `entity` is `modifier` and `action` is `upsert` | Modifier option, with `id`, `modifierGroupId`, `name`, `priceDelta`, `isActive`, `position` and `ingredientDeltas`. Built (LUM-54). |
| `discount` | `Discount` of the selling settings area | nullable | filled when `entity` is `discount` and `action` is `upsert` | Preset discount, with every field of `Discount`. Built (LUM-51). |
| `role` | object of the roles area | nullable | filled when `entity` is `role` and `action` is `upsert` | Permission snapshot and role version. A till skips a permission name it does not know. |
| `staffProfile` | `DeviceStaffProfile` of the staff area | nullable | filled when `entity` is `staff_profile` and `action` is `upsert` | Name, role, PIN verifier and lock state (items 16 and 17; `staff.md`). |
| `cashRefund` | `CashMovement` of the shifts area | nullable | filled when `entity` is `cash_refund` and `action` is `upsert` | A `cash_refund` movement of a shift of this device. Its `id` is the id of the refund. Built (LUM-74). |
| `ingredient` | `DeviceIngredient` of the catalogue area | absent unless filled | filled when `entity` is `ingredient` and `action` is `upsert` | Ingredient, with `id`, `name`, `unit`, `isStocked` and `costAmount`. Pulled by `cashier-desktop` only. Built (LUM-298). |
| `saleRefund` | `DeviceSaleRefund` | absent unless filled | filled when `entity` is `sale_refund` and `action` is `upsert` | A refund of a sale that this device made, with `id`, `saleId`, `createdAt` (as in `RefundSummary`) and `lines` (`saleLineId`, `quantity`) in the order of the receipt. It has no amount: what is left of a line follows from the quantity (`refundedAmount` in [sales-refunds.md](sales-refunds.md)). Settled by the session on 25 December 2026 (LUM-306). |

Every body field is null when `action` is `delete`, and `ingredient` and `saleRefund` are absent. Sales are never pulled.

### DeviceOutletConfig

In the first build of `pullChanges` (LUM-48) the body had only the fields of `outlets.md`, "DeviceOutletConfig, fields of this area", without `address` and `phone` (LUM-298) and `receiptPrefix` (LUM-394). The fields below join it in the issue of the area that owns each, and each addition bumps the cursor prefix ("Cursor text" under `pullChanges`). Settled by the session on 20 December 2026 (LUM-48). `pbjtRate`, `isTaxInclusive` and `tenders` are built (LUM-50, "Cursor text" under `pullChanges`), and so are `headerText`, `footerText`, `paperWidth`, `orderTicketEnabled` and `printers` (LUM-52). The body now holds every field of this table.

What the till bills and prints with, read from the outlet pull entity. Proposal, built from what the selling settings area says the device needs. The outlets PRD (LUM-A-34) owns the outlet itself. Its other fields that the till needs, such as the outlet name, time zone and the device code letter, are added by the outlets area and are not defined here. This is the one outlet pull entity. Tenders have no separate pull record.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `pbjtRate` | string decimal | required | `^(0\|[1-9][0-9]?)(\.[0-9]{1,2})?$`, 0 to 10, written without trailing zeros | PBJT percent that applies to the outlet: the outlet override, or else the tenant rate. The pattern is the one of `BillSettings.pbjtRate`, and the server writes `10`, `8.5` and `0.05`, never `10.00` or `8.50`. Settled by the session on 20 December 2026 (LUM-50). |
| `isTaxInclusive` | boolean | required | | The tenant switch of the bill settings. No outlet overrides it. |
| `headerText` | string | nullable | max 300 | Receipt header. Null prints nothing. |
| `footerText` | string | nullable | max 300 | Receipt footer. Null prints nothing. |
| `paperWidth` | string | required | `mm58` or `mm80` | Paper width of the outlet's receipt printer, as `PaperWidth` of the selling settings area. |
| `orderTicketEnabled` | boolean | required | | Whether the order ticket prints as a second slip. |
| `tenders` | array of `DeviceTender` | required | active tenders only, in cashier order | Tenders the outlet accepts. A tender turned off leaves this list. The cashier order is the array position of the last `replaceOutletTenders` of the outlet, not `Tender.sortOrder`. A new outlet has the `cash` tender only. Settled by the session on 20 December 2026 (LUM-50). |
| `printers` | array of `DevicePrinter` | required | at most 5, oldest first | Printer records of the pulling device, as the selling settings area defines them, with the raw `paperWidth` that may be null: the device applies the outlet width itself. Another device of the outlet has its own printers and never sees these. A device with none gets `[]`. Settled by the session on 20 December 2026 (LUM-52). |

`DeviceTender`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Tender id. Sales name it in `SaleTender.tenderId`. |
| `kind` | `TenderKind` | required | | Kind of tender. |
| `name` | string | required | 1 to 40 | Label the cashier sees, as `Tender.name` of the selling settings area. |

The outlet body holds values of the tenant, so a write that changes one stamps every outlet that is not archived, each in its own scope, in one statement that takes their versions. These are a change of the tenant rate or of the `isTaxInclusive` switch, and a rename or a deactivation of a tender that outlets hold, which stamps the outlets that held it. A write for one outlet, such as its rate override, its tender selection or its receipt settings, stamps that outlet only. No nil-scope entity carries these values, so a till never merges an override with a tenant record. Settled by the session on 20 December 2026 (LUM-50). A write of a printer of a device stamps the outlet the device is in now, as an `upsert`, so every device of that outlet gets the outlet body again and keeps only its own printers. A device that was enrolled again into another outlet carries its printers there. A write that changes nothing, and a repeat of a create, stamp nothing. Settled by the session on 20 December 2026 (LUM-52).

## Operations

Both operations are tagged `sync`, are called by a cashier device with its device credential, and take no role permission. Staff permissions are checked on the device when the op is made (`sales.sell` to sell, `sales.manual-discount` for a manual discount, `sales.manual-price` for an open price, names are proposals, roles PRD LUM-A-32). Which operation each device state may call, and the 401 and 403 failures, are in [conventions.md](conventions.md), "Credentials and permissions". Shared failures (`invalid_body`, `invalid_query`, `payload_too_large`, `rate_limited`, 500 and 503) are in [conventions.md](conventions.md), "Shared failures". Neither operation is paged, so the cursor of `pullChanges` is its own style.

### pushOperations

- Method and path: `POST /sync/push`
- Request: body `SyncPushRequest`. Headers `x-request-id` and `x-lumio-app`, as in the pull, with the same check. Settled by the session on 20 December 2026 (LUM-49).
- Response: 200, `result` is `SyncPushResult`. The device sends batches of at most 50 ops until its outbox is empty.
- Errors:
  - 401 and 403: the device credential, as in `conventions.md`. A revoked device is refused with 403 `E-170005` once it has confirmed an empty outbox, or 7 days after it was revoked, also with an access token that has not expired. A token of an enrolment that ended is 401.
  - 409 `E-200001`: `deviceEpoch` is stale, so the device was reset or enrolled again. Nothing is applied and no contact is written. The device stops and asks for a new enrolment. Its outbox is kept and pushed under the new epoch, see Rules.
  - `payload_too_large` (413 `E-100006`): body over 1 MiB, refused before it is read.
  - `invalid_body`: batch invalid, see "How strictly the server reads an op". Field names point at the cause.
  - `invalid_query`: `x-lumio-app` is missing or not a cashier app (`E-100008`).
  - `rate_limited` (429): push budget exceeded, which is the case when the device has a push running (answered at once, only the first call with a new access token waits for that push: `devices.md`, "refreshDeviceToken"), when the body does not fit in the 8 MiB of bodies that may wait for an ingest place (answered at once), and when the push waited 5 seconds for an ingest place and none came free. `Retry-After` header and `meta.retryAfterSeconds`, 2 seconds. The same answer with 900 seconds when the first op must be quarantined and the quarantine budget of the tenant is spent (Rules, Quarantine budget). Counts as contact, except when the same device has a push running, which leaves the contact to that push.
  - 500 and 503: the batch is not applied, or it is and the answer to its commit was lost. The device sends the same ops again, and the stored ones answer `duplicate`.
- Rules:
  - Idempotency (proposal, `docs/research/sync.md`, "Safe-build checklist", rules 1 and 8): an op is known by `id` and by (device, `createdEpoch`, `sequence`). The server stores a SHA-256 of its own canonical form of the op: the JSON object `type`, `version` and `payload`, where `payload` holds every non-null field of the op that is not one of the envelope fields `id`, `createdEpoch`, `sequence`, `type`, `version` and `createdAt`, with the keys sorted at every level, no whitespace and the escapes of `serde_json`. The device never computes it, so there is no RFC 8785 and the form must never change, or every replay becomes `E-200004`. It is built from the JSON as received, so a field the server does not know changes it, and the op of a type the server does not know has a hash too. Settled by the session on 20 December 2026 (LUM-49). Same keys and same hash gives `duplicate`, and a replay of an op that was quarantined answers `quarantined` with the code it was stored with, so a lost answer does not turn a parked op into a dropped one. Same (device, `createdEpoch`, `sequence`) with another hash, or same `id` with another hash, gives `quarantined` with `E-200004` and raises an alert (clone or restored device).
  - Stale epoch (`E-200001`): the request `deviceEpoch` is not the current enrolment of the device, so nothing is applied and the device asks for a new enrolment. The outbox survives it. After the new enrolment of the same device it pushes the surviving ops unchanged, each with the `createdEpoch` and `sequence` it was queued with, oldest epoch first, under the new `deviceEpoch`. New ops take the new epoch and restart at sequence 1. The server books each op to the outlet of the enrolment of its `createdEpoch`, never to the outlet of the credential that pushes it, so the sales of outlet A stay in outlet A after the device is enrolled again for outlet B. An op whose `createdEpoch` is no enrolment of this device is quarantined with `E-200003`, field `createdEpoch`, kept aside in the quarantine table only, and not acknowledged: it has no sequence of any epoch, and sending it again gets the same answer and stores nothing more. A till that became a new device still pushes what it had not sent, which ends up there. Proposal (C115). Settled by the session on 20 December 2026 (LUM-49).
  - Order: the server takes ops in `sequence` order within each `createdEpoch` and expects the highest acknowledged sequence of that epoch plus 1 next. Sequences at or below it are `duplicate`. A gap stops processing: the op after the gap and all later ops get `not_processed` with `E-200005`. A device that lost ops cannot move on until it fills the gap, so it must never skip a sequence.
  - Transaction (proposal): a batch is applied in one transaction with a savepoint per operation, so one bad operation rolls back alone and the acknowledged sequence moves with the data. The tenant is set once per batch, first, so row-level security holds. Settled by the session on 20 December 2026 (LUM-49): the device row is locked first, so two batches of one device never overlap, also across two server processes. An op's own failure is a database error of class 22 (data) or 23 (constraint): that op is rolled back and quarantined `E-200003`, except a clash on the id of an applied op, which is `E-200004`. Any other database error, such as a lost connection or a statement that ran too long, ends the batch with 500 or 503 and nothing of it is stored. Two batches that lock profiles, the device or the stock of an outlet in opposite order can deadlock. The database ends one with an error, the till sends the same batch again, and that is safe because every op is idempotent.
  - The acknowledged sequence of an epoch is the highest sequence of its stored ops, and an op is stored only as the next sequence, so the stored ops of an epoch have no gap. A quarantined op is stored too, with its code, so the answer to a replay needs no other table. Settled by the session on 20 December 2026 (LUM-49).
  - Quarantine (proposal): an operation is quarantined in three cases only: `E-200002` (unsupported type or version), `E-200003` (not valid JSON for its type, or the filled payload field does not match `type`) and `E-200004` (its id or sequence is already held with other content). Every other broken rule on a readable sale is accepted and flagged. A quarantined op is stored verbatim in a quarantine table, its sequence is acknowledged, its result is `quarantined`. An alert is logged for every push that adds to the quarantine (item 11): one error event with `alert` `sync_quarantine`, the `count` and the `codes` of the ops it added, and of the first one the code, the tenant, device, op id, `createdEpoch`, sequence, type, field and SQL state, and never the payload or the text of a database error. Settled by the session on 20 December 2026 (LUM-49) and on 24 December 2026 (LUM-249). The shift and cash movement ops exist since LUM-56, `sale.create` since LUM-59 and `refund.create` since LUM-140, so a deploy that lacks an op type parks it as `E-200002` for good, and no real till may push to it. A quarantined op is not in reports, and the day-close report shows the count as a warning (`quarantinedOperationCount`, shifts area). The row also keeps the path of the wrong field, and a later push that applies the same operation or record marks the row as solved (`platform.md`, "Failed operations"). Built in LUM-360.
  - Flags (proposal, C10, C67, C68): every other payload problem is accepted and flagged, and the result is `applied` with the flags set in `SyncOperationResult.flags`. The server checks the sale arithmetic ("How the server reads a sale") and the staff member's role permission and only flags a mismatch. A sale gets `flags` of `SaleFlag` (sales area), listed in the result as `SyncOperationFlag` values: `unknown_reference` (unknown item, tender, staff member or shift, with the reason codes `E-400009`, `E-400010`, `E-400011` and `E-150010`), `receipt_number_reused` (`E-400012`), `totals_mismatch` (`E-400013`, or `E-400014` for stock), `staff_lacked_permission` and `clock_out_of_range` (no code).
  - A `shift.open` is never quarantined for a payload problem, so the sales of its shift are never held back.
  - What ingest does not reject: a sale is never refused because the shift is closed, the subscription lapsed, the device is past 7 days, the clock looks wrong, the catalogue changed since or an item was archived. The server accepts the device's prices as facts and never recomputes them. `soldAt` gives the business date in the outlet zone and cut-off. The server stores the device time and the receive time, and flags a time in the future or older than the lock. Proposal (C68).
  - `sale.create` effects: writes sale, lines, modifiers, discounts, taxes and tenders, and adds the cash to the shift ("How the server reads a sale"). Stock effects are owned by the stock area and are built (LUM-60): an item with a recipe deducts its ingredients by `recipeVersionId`, a stocked item with no recipe deducts itself. The server stamps the cost on the lines, at the moving average or at the typed cost of the item while there is no average, writes negative stock into the ledger as it is and never rejects for it (Q20). Uniqueness uses the device and its sequence, never the business date.
  - `shift.open`, `shift.close` and `cash_movement.create` effects are defined by the shifts area. They need an earlier `shift.open` of the same device, which the sequence order guarantees. A second `shift.open` on a device, and a close or movement that arrives after a back-office force close, are accepted and flagged, never quarantined, so no cash fact and no sale that names the shift is lost. A payload problem in these ops is flagged by the shifts area and is not a reason to quarantine, except an op that cannot be read (`E-200003`) or an id held with other values (`E-200004`). A close or a movement that arrives before its `shift.open` is kept and flagged `unknown_reference` (shifts area, "Ingest rules"), and a movement counts in the shift when it arrives. The shifts area codes `E-150010`, `E-150011` and `E-150012` have no HTTP status and refuse nothing. Each is the reason behind a flag of an op that ingest accepted, kept on the server record. The result lists the `ShiftFlag` value in `flags` (as a `SyncOperationFlag`).
  - `staff_lock.report`: a `hard_lock` locks the profile under the conditions of `staff.md`, "Wrong PINs and locks", and `StaffLockReportPayload` lists how the server applies it.
  - Contact: a call that gets 200 or 429 is contact, and a 413, an `invalid_body`, an `invalid_query` or a 409 is not. The server writes the device's `lastContactAt` at most once a minute per device, and `offlineLockAt` is that time plus 7 days. A 429 because the same device has a push running writes nothing and leaves the contact to that push, which writes it when it reaches its contact write. A 429 because the server is busy writes it in a transaction of its own that does not wait for the device row, so a refused call holds no connection while another call of the device runs, unless it is the first one with a new access token. Proposal (item 5). Settled by the session on 20 December 2026 (LUM-49).
  - Budget (settled by the 7-day load test, LUM-61): at most 50 ops and 1 MiB per request (the 1 MiB bounds a sale as a whole too: about 6,000 options without ingredient deltas fit, and fewer with them, and a request over it answers 413 and stores nothing), one request in flight per device, ingest concurrency 2, and a 429 tells the device to wait 2 s. On a dev PC held to one core and 640 MiB for PostgreSQL, a backlog of 3,500 sales drains in 21.2 s from one till and in 96.3 s from five tills together, with no 5xx, and the API peaks at 183 MiB against its line of 200 MiB (`docs/stack.md`, layer 3, Measured). These times are a lower bound for the VM. Settled by the session on 21 December 2026 (LUM-61).
  - Fair ingest places (Settled by the session on 22 December 2026 (LUM-89)): a push whose body is read waits up to 5 s, in the order the pushes came, for one of the 2 ingest places, and at most 8 MiB of waiting bodies are held in all, so a till that was just served does not get the next place before the tills that came first. A push waits only for the place: the second push of a device is still refused before that wait, and a refusal still tells the device to wait 2 s. Its answer can therefore come 5 s later than the batch takes, and a statement of the batch can wait up to 5 s more for a lock, so a client sets a read timeout of at least 30 s for the push call. The default read timeout of OkHttp, which the Android app uses, is 10 s (<https://github.com/square/okhttp/blob/master/okhttp/src/commonJvmAndroid/kotlin/okhttp3/OkHttpClient.kt>, checked 22 December 2026), and that is too short: a client that gives up closes the connection, the server drops the push and rolls its batch back, and when every till waits about 5 s a batch that takes more than about 5 s would never commit. A push that timed out on the client is safe to resend: it gets 429 while the first one still runs, and `duplicate` for what the first one stored. A push that waits when the server is told to stop can outlast the 10 s shutdown drain, and it is then cut off and rolled back, so the device resends it. On the dev PC of `docs/stack.md`, layer 3, 15 tills of 500 sales each drained with about 50 % of the requests answered 429 and finish times from 5 s to 57 s before, and with 1 % to 5 % answered 429 and finish times 3 s to 6 s apart after. Five tills of 3,500 sales finished within 0.3 s of each other, against 51 s to 96 s before, with no 429. On a slower server the wait of the later tills passes 5 s, they are refused, and they rejoin the queue at the back, so the order stays near round robin (assessment). LUM-72 measures it on the VM.
  - Movement budget (Settled by the session on 21 December 2026 (LUM-61)): the sales and refunds of one request write at most 20,000 stock movements in all. A refund counts as a sale does in all that follows (settled by the session on 23 December 2026, LUM-140). A push holds the stock lock of its outlet until it commits (`stock.md`, point 10), and a request of sales with a 100-ingredient recipe and 200 lines, which writes up to 280,000 movements within the 1 MiB, held it for 14.6 s in the load test. The stock receipts of the owner and the pushes of another till of the outlet then met the statement timeout of 5 s and got 500 (503 `E-100004` since LUM-64, which maps a statement timeout to it on every route). The ingest stops before the first sale that would pass the budget, and that sale and every later operation answer `not_processed` with `E-200005`, so the device sends them in its next request. A sale is stored whatever it writes when no earlier sale of the request wrote a movement (a shift operation, a duplicate or a sale that moves no stock does not count), so a sale is never refused for its size. The count is what the sales of this request wrote, and a `duplicate` writes none. A request writes at most 20,000 movements, or the movements of its first sale that writes any when that is more, which is about 31,000 for the largest sale the contract allows. The movements of a sale go in chunks of 2,000 rows per statement, so no statement grows with the size of the sale. The limits are measured on a desktop core. LUM-72 measures the lone largest sale and a batch of 20,000 movements on the VM with its CPU credits used up. The chunked insert keeps each statement small meanwhile.
  - Quarantine budget (Settled by the session on 24 December 2026 (LUM-249)): the quarantine of one tenant takes 64 MiB in a rolling 24 hours, because all tenants share one disk. Each stored op counts its size in the database before compression plus 1 KiB, whatever it was quarantined for. The op that passes the budget is still stored, and so is one request of each other till that pushes at that moment.
    - An op that is in the quarantine already, with the same device, `createdEpoch`, `sequence`, `id` and hash, gets the same answer, also when the budget is spent. It adds no row and no alert.
    - Past the budget nothing is stored and no sequence is used up. The op that must be quarantined and every later op of the request answer `not_processed` with `E-200005`. The till sends the rest again, now with that op first.
    - When that op is the first of the request, the answer is 429 `E-100007` with a `Retry-After` of 900 seconds, not 200. A till sends `not_processed` ops again at once, so a 200 that took nothing would make it send the same batch without a pause. After a 429 it waits and keeps its outbox. The 429 is contact, so the till does not lock while it waits, and it stores the unsent count, all ops of the request included, so a stock count still warns. It sells on meanwhile, and its new ops wait in the outbox.
    - The budget frees itself as rows pass 24 hours. No row is deleted for it. Other tenants, and the tills of the tenant that send no such op, notice nothing.
    - The push that spends the budget logs one error event with `alert` `sync_quarantine_budget`. When two tills spend it together at the same moment, it can be missing, and the `sync_quarantine` events of both are still there. An op that is turned away logs a warning, which alerts nobody.
  - Where the budget is kept (Settled by the session on 20 December 2026 (LUM-49)): not in the per-IP limiter of the clients. That limiter runs before authentication and counts one address, so it cannot count a device and its 429 would not be contact, and the tills of one shop share an address and drain their backlogs together. The push route takes the device's place in an in-flight set right after authentication, before it reads the body, and refuses a second push of the device with 429. It takes one of the 2 ingest places after the body bytes are read and before they are parsed, so a slow upload holds no place and at most 2 bodies are parsed at once. A push that comes while both places are taken waits for one, in the order of arrival, for up to 5 s, and its body counts against a waiting room of 8 MiB that is refused at once when it is full. A device in flight holds up to 1 MiB of raw body, one per device, and it holds it while it waits too. The set lives in one process, and the lock on the device row covers a second one during a deploy. The numbers are constants of the route (`src/api/sync/budget.rs`) that the load test (LUM-61) settled and that a change must run again, and 50 ops stays under the 64 savepoints after which PostgreSQL slows every snapshot. This overturns the review note "device rate budget in `CLIENT_GROUPS`" of LUM-48.
  - Order of the checks (Settled by the session on 20 December 2026 (LUM-49)): the credential (401, then 403), the device's place (429), the body bytes (413, or `invalid_body` for a content type that is not JSON), the ingest place (a wait of up to 5 s, then 429), the parse and the fields of the request (`invalid_body`, which includes malformed JSON, so a busy server answers it with 429), the `x-lumio-app` header (`invalid_query`), the request `deviceEpoch` as text (409, which writes nothing), then one transaction: the device row is locked (a token of an enrolment that ended is 401 here, a drained device 403), contact, the ops, the device row update, the answer, and last the stamps of the profiles that were locked and of the refunds of sales that another till made.
  - Order of the checks inside one op at the next sequence (Settled by the session on 20 December 2026 (LUM-49)): the type and the version (`E-200002`), the payload fields (`E-200003`), then the row that acknowledges the op is stored, where an id that an applied op holds already is `E-200004`, then the effect. An op of an unknown type whose id is held by an applied op is therefore `E-200002`, not `E-200004`. Both are quarantined and acknowledged.
  - Device writes (Settled by the session on 20 December 2026 (LUM-49)): `lastSyncAt` is set when `pendingOperationCount` is 0 and no result is `not_processed`. `drainedAt` is set when the device is revoked, `operations` is empty, `pendingOperationCount` is 0 and an earlier push since the revoke set `lastSyncAt`, so the server has answered `revoked` before. That call is still 200 with `status` `revoked`, and the next call gets 403. So the first idle ping after a revoke does not end the push of a till that has not heard of it. An answer that was lost counts as given (Settled by the session on 23 December 2026 (LUM-120)). So a till whose ping lost its answer can close its own window with the next ping while a shift is open. It avoids that by sending an empty batch with `pendingOperationCount` 1 before each ping, which moves neither time, and by sending the ping only when the answer does not say `revoked`. The unsent count of the device is 1 until the ping, or until the next push when the ping never comes, and a stock count of that time counts the till in `pendingDeviceCount` (LUM-348). The push also stores the unsent count of the device, which is `pendingOperationCount` plus one for each `not_processed` result, in the same transaction and under the same device lock (Settled by the session on 21 December 2026 (LUM-58)). The device counts its outbox before it sees the results, so a skipped operation stays unsent and is added. A push that leaves the unsent count as it was and sets neither `lastSyncAt` nor `drainedAt` writes nothing. A refused push writes nothing, except the 429 of a spent quarantine budget, which writes the count, and a device that enrolled before this starts at 0 until its next push. A till with nothing to send still pushes an empty batch with `pendingOperationCount` 0 on a timer, every 15 minutes while it is online (assessment), and once after each business-day cut-off. That moves `lastSyncAt`, which is the only way a till that is idle, or that never sold, stops holding the day close open (`mayHavePendingSales`, shifts area). Settled by the session on 21 December 2026 (LUM-64).
  - Blocked devices (revoked, past the 7-day lock, tenant `read_only`): the server accepts every op type, so the open shift can be closed. Proposal (O7). A revoked device gets `deviceState.status = revoked`. It may push until it confirms an empty outbox, or for 7 days after revocation, whichever is first. Then its credential stops working. The till confirms with an empty batch with `pendingOperationCount` 0, sent after an answer with `status` `revoked` to a push that left nothing unsent, and wipes itself after the answer to it. The batch with `pendingOperationCount` 1 before a ping is no such push. A till that heard `revoked` from it sends the batch with 0 twice, and wipes after the second answer, or after a 403 `E-170005` to it (LUM-348). So from the first answer with `status` `revoked` the till stops the timer ping and sends an empty batch only when it has no open shift and is ready to wipe. Its stock records can no longer be sent and leave the queue first (`stock.md`, "Records that waited"). A till that wipes without it stays in the day-close list until the 7 days end. Proposal (C69). The confirmation after a `revoked` answer is settled by the session on 23 December 2026 (LUM-120). The `hard_lock` reports of a revoked device are stored and change no profile. Reports and export stay available through the web.
  - Minimum client version (proposal, `docs/research/sync.md`, "Safe-build checklist", rule 6): a device below `minClientVersion` gets `updateRequired: true` and its push is still accepted, old op versions included. `updateRequired` never blocks selling.
- Status: Proposal (O1.SYN, the protocol details are assessments). The 7-day offline rule, the custom op log and the stock-at-payment rule beneath it are Decided (Q13, Q15, Q20).

### pullChanges

- Method and path: `POST /sync/pull`. POST, not GET, so it can stamp contact and carry the epoch and version, and because no GET changes state (item 23). Action-style paths are allowed. Proposal (C85).
- Request: body `SyncPullRequest`. Headers `x-request-id` and `x-lumio-app`, which says which app calls: `cashier-android` or `cashier-desktop`. A missing or other value, `owner-android` included, is `invalid_query` on `x-lumio-app`. Settled by the session on 20 December 2026 (LUM-48).
- Response: 200, `result` is `SyncPullResult`. `hasMore` and `nextCursor` sit in `result`.
- Errors:
  - 409 `E-200001`: stale `deviceEpoch`.
  - `invalid_body`: `limit` out of range.
  - `rate_limited`: budget exceeded. Counts as contact. The pull has no budget of its own, and the route documents no 429. The device budget of `pushOperations` does not cover it. Settled by the session on 20 December 2026 (LUM-48). Settled by the session on 20 December 2026 (LUM-49).
- Rules:
  - Gap-free cursor (proposal, `docs/research/sync.md`, "The change-cursor trap in PostgreSQL", assessment): every write to reference data takes the next value `v` of a per-tenant counter as its last statement and stamps the changed rows with it. The row lock is held to commit, so a pull for `v` above the cursor never skips a row. The cursor encodes the last `v` and is opaque to clients. Never `updated_at` alone.
  - Content: the latest state of each record changed after the cursor and visible to this device (its tenant and outlet), coalesced. A record created and deleted inside the window arrives as one `delete`.
  - Lost access is a delete and new access is an upsert (proposal): an item made unavailable in the outlet, and a staff member removed from the outlet arrive as `delete`. A tender turned off arrives as an `upsert` of the outlet, because tenders travel inside it. A device moved to another outlet gets `reset: true`.
  - Tombstones are kept at least 30 days, longer than the 7-day lock plus a margin (`docs/research/sync.md`, "Other traps and how real systems handle them", assessment). An older cursor gets `reset: true` and the first page of a full download.
  - Purge (settled by the session on 20 December 2026, LUM-48): the job `purge_sync_tombstones` runs hourly and removes the `delete` rows that are 30 days old, and raises the `purged_through` of each tenant to the highest version it removed, locking the counter of the tenant first. A cursor below `purged_through` gets `reset: true`, so a device that was away for longer than the tombstones live downloads everything again, and a device at or above it is not affected. Nothing else reads a row the purge removed: an `upsert` row is never purged, and a `delete` row is read only through a cursor below its version.
  - Restore (settled by the session on 22 December 2026, LUM-111): a database restore sets the counter of each tenant back, so a till could hold a cursor that later changes pass, and a pull would send it only the newest ones with `reset` false. After a restore the operator runs `db/after_restore.sql` (`docs/runbook.md`, "Real restore"), which moves `v` and `purged_through` of every tenant 1,000,000 versions ahead, a tenant without a counter row included. Every older cursor is then below the horizon and gets `reset: true`, as the table of `pullChanges` says. The restore also loses the operations that the server acknowledged in the lost minutes, so a till sends them again (Settled by the session on 23 December 2026 (LUM-121)). A pull that answers `reset: true` may mean that the server went back. In the local transaction that stores that page, the till puts back into its outbox every operation it still keeps that it made under its current `deviceId`, the quarantined ones included. It pushes them unchanged, in the order that `operations` asks for, and one that the server still holds answers `duplicate`, or `quarantined` again. It does not send the kept operations of an earlier `deviceId`, which the server would quarantine, and does not delete them early. Settled by the session on 23 December 2026 (LUM-126). The stock records that it keeps go back into the outbox with them (`stock.md`, "Records that waited").
  - Order of the checks (settled by the session on 20 December 2026, LUM-48): the credential (401, then 403 for a revoked device), the body (`invalid_body`), the `x-lumio-app` header (`invalid_query`), the epoch (409 `E-200001`, which writes nothing), then the contact write, then the cursor.
  - Cursor text (settled by the session on 20 December 2026, LUM-48): the cursor is opaque to a client. The server writes it as `v8.<fingerprint>.<epoch>.c.<version>` for "every change up to this version" and as `v8.<fingerprint>.<epoch>.s.<version>.<entity>.<id>` for "a full download fixed at this version, up to this record". The fingerprint is the first 8 hex characters of a SHA-256 of the permission names, because the Owner role grows with them and no write stamps that. A cursor that does not parse, names another epoch or fingerprint or a version the server does not hold, or is older than the purge horizon, starts a full download with `reset: true`. A field added to a pulled body bumps the prefix by hand, so every older cursor downloads everything again. The prefix was `v2` after the outlet body gained `pbjtRate`, `isTaxInclusive` and `tenders` (LUM-50), and was `v3` after it gained `headerText`, `footerText`, `paperWidth`, `orderTicketEnabled` and `printers` (LUM-52). Settled by the session on 20 December 2026 (LUM-51): the prefix stayed `v2` when a new entity is added, because the prefix guards records that exist but were not stamped after a body gained a field, and a new entity has no such records. `discount` is a new nullable key of `SyncPullChange`, not a field of an existing body, and its table starts empty, so every discount is stamped by its own create. A snapshot cursor of an older build that stopped in `staff_profile` continues into `discount`. The prefix is `v4` since the item body gained `modifierGroupIds` and `currentRecipeVersionId` (LUM-54), and a cursor of the prefix `v3`, `v2` or `v1` starts a full download. Settled by the session on 20 December 2026 (LUM-54). The prefix is `v5` since the item body gained `thumbnails` (LUM-55), and a cursor of the prefix `v4` or an older one starts a full download. Settled by the session on 20 December 2026 (LUM-55). The prefix was `v6` after the entity `cash_refund` (LUM-74). The prefix was `v7` after the item body gained `saleKind` (LUM-133). One bump covers every field added before the next release, `reason` of `CashMovement` (LUM-134) included, because only a deployed binary hands out a cursor. Settled by the session on 23 December 2026 (LUM-133). The prefix is `v8` since the entity `sale_refund`, because the refunds before it were never stamped, so the cursor texts above read `v8`. Settled by the session on 25 December 2026 (LUM-306). The fingerprint of `cashier-desktop` also covers a number of its own, raised when the bodies of the desktop alone gain a field, so a cursor of one app starts a full download for the other. The fingerprint of `cashier-android` stays the one above, so its cursors are kept. `address`, `phone` and `hasAllOutlets` raise nothing for Android: an Android till gets them with the next change of the record. Settled by the session on 24 December 2026 (LUM-298). `receiptPrefix` of the outlet raised the number of the desktop in the same way, so that a till that pulled from an older release after a rollback gets it again (LUM-394). A client that learns a field after the API sends it drops its cursor once, because the older client did not keep the value.
  - Read order (settled by the session on 20 December 2026, LUM-48): the pull reads the counter `v` first, then the changes with a version above the cursor and up to `v`, one row more than `limit` to know `hasMore`, then the purge horizon. `nextCursor` is the last version of the page when `hasMore`, else `v`. A full download reads `v` before any body. The reads run in one transaction at read committed, so the writers that commit between two of them are never skipped: a writer takes its version as its last statement and holds the counter lock to its commit.
  - Action (settled by the session on 20 December 2026, LUM-48): the server decides it at pull time, per record, on the highest version in the window. A record the device may see now is an `upsert` with its body, and any other is a `delete`, whatever the writer saw. The stored action only marks the rows the purge may remove.
  - Scope: the outlet record is the outlet of the device. Every role of the tenant goes to every device, and so does every discount that is on. A discount that is off is a `delete` at every device, so a device that held it drops it. A device can get a `delete` for a discount it never held, and ignores it. Only a discount created off, or a full download, sends nothing. The stamp is in the nil scope. Settled by the session on 20 December 2026 (LUM-51). A staff profile goes to the devices of its outlets, and a profile of all outlets to every device, while it is active. Every ingredient that is on goes to every desktop cashier, whichever outlet sells the items that use it (LUM-298).
  - Catalogue scope: a category and an item are each stamped once, in the nil scope, and every device reads that row. The device's outlet decides what it means: an item is an `upsert` when it is active, is not an ingredient and is not unavailable in the outlet of the device, and a `delete` otherwise. A category is an `upsert` while it is active. A device can get a `delete` for an item or category it never held, and ignores it. In a full download the categories come before the items, but a till still accepts a `categoryId` it does not hold yet: a category created after the category pages were read, or an item moved into a new category whose own change comes later in the log, can reach the device in a later page. Settled by the session on 20 December 2026 (LUM-53).
  - Full download: a null or reset cursor pages through a snapshot fixed at the first page, then continues with changes after that point. Each page is stored in one local transaction together with `nextCursor`, and the till keeps pulling while `hasMore`. With `reset: true` it keeps selling with the reference data it holds, stores the pages beside it, and replaces the old data in the transaction that stores the page with `hasMore` false. A new `reset: true` starts the set over. After a new enrolment it deletes the old data first and sells only after that last page. Settled by the session on 23 December 2026 (LUM-126).
  - The app decides the costs and recipes: `cashier-desktop` gets `costAmount` and `recipeLines` of an item and the entity `ingredient`, and `cashier-android` gets none of them, not even as null. The header is not checked against the device, so any device credential can read the costs by naming the desktop (C111). The desktop shows them to staff whose pulled role has `costs.view`. An ingredient that is switched off or made an item on sale is a `delete` of the `ingredient`. A change of a cost or of an ingredient stamps the item or the ingredient, and a change of the moving average stamps nothing, because it is not pulled. Android is sent nothing for an ingredient stamp. Settled by the session on 24 December 2026 (LUM-298).
  - A device sells while pulling and must tolerate any order of changes inside one page.
  - Role snapshot: `role` records carry the version so permission checks work offline.
  - Server time, lock and state: `serverTime`, `offlineLockAt` and the subscription status come on every page.
  - A below-minimum client gets `updateRequired: true` and the pull works as usual. The server never withholds changes for an old version in release 1 (settled by the session on 20 December 2026, LUM-48). A later body that an old app cannot read is a reason to refuse then, not now.
  - A pull counts as contact, so a locked device that pulls learns it is unlocked and a lapsed tenant learns it paid. The server writes `lastContactAt` with one conditional update in the transaction of the pull, at most once a minute per device, and `offlineLockAt` is the value after it. `getSubscriptionStatus` writes no contact. `deviceState.subscription` is read in the same transaction and equals the body of `getSubscriptionStatus` for the tenant. A tenant in `read_only` can pull. `deviceSellingAllowed` is false for a revoked device or when `subscription.sellingAllowed` is false, and `updateRequired` never changes it. A revoked device gets 403 `E-170005` on the pull, so `deviceState.status` is `active` in a pull answer, and `revoked` appears in the answer of `pushOperations` only. (Settled by the session on 20 December 2026, LUM-48.)
  - Sales are pushed only. A device does not receive another device's sales in release 1.
  - Cash refunds (Settled by the session on 21 December 2026, LUM-74): the entity `cash_refund` is one `cash_movement` of the kind `cash_refund`, stamped `upsert` in the transaction of the refund, after its audit entry, with the outlet of the sale as scope. It is never a delete, because a movement is never removed. A till gets the change only when the movement is in a shift that this device opened. For any other till the loader finds no body, the change is left out of the page, and the cursor still moves past it. A full download holds the cash refunds of the open shifts of the device, so a till that was wiped learns the cash it must count. A refund that `createRefund` made reaches the till this way, whoever called it. A pushed refund stamps no `cash_refund` change. One that names the shift of another till lowers the cash of that shift, and that till learns it only from a full download while the shift is open. The id of the movement is the id of the refund, so the till counts its own refund once ("How a till refunds"). Settled by the session on 23 December 2026 (LUM-140). A page may hold fewer changes than `limit`, and none at all while `hasMore` is true, when changes of other tills were left out of it. The client keeps pulling until `hasMore` is false and never takes an empty page for the end. The cursor prefix is `v6` for this entity: a `v5` cursor gets `reset: true`, which re-reads the reference data once, because a till that held a `v5` cursor was never stamped for the refunds before it.
  - Refunds of the sales of the till (settled by the session on 25 December 2026, LUM-306): the entity `sale_refund` is one stored refund, never a delete, and its scope is the outlet of the sale. A till gets it only when it made the sale and works in its outlet, whoever refunded and by any tender. For any other till it is left out of the page, as a `cash_refund` is. `createRefund` always stamps it. A pushed `refund.create` stamps it only when another till made the sale, after every operation of the push. A repeat and a clash stamp nothing. A refund of which only the cash counts is not stored and stamps nothing until the till sends it again. A page of changes holds every such refund, and a full download those of the sales whose `soldAt` is in the last 14 days.
- Status: Proposal (O1.SYN). Cursor design, tombstones and reset are assessments of `docs/research/sync.md`.

## Error codes (block 20)

Operation envelope only. Shared failures are in [conventions.md](conventions.md), "Shared failures". Payload rules use the owning area's codes.

| Code | Status | Where | Meaning |
|---|---|---|---|
| `E-200001` | 409 | push, pull | Device epoch stale. |
| `E-200002` | per op | push | Unsupported op type or version. |
| `E-200003` | per op | push | Payload shape invalid, or the filled payload field does not match `type`, or a database refusal of its data, or a `createdEpoch` that is no enrolment of the device (not acknowledged). |
| `E-200004` | per op | push | Same sequence in one epoch, or same op id, seen with different content. Kept aside only, since the sequence is taken. |
| `E-200005` | per op | push | Not processed because of a sequence gap, because the sales and refunds before it in the request used up its budget of stock movements, or because the quarantine budget of the tenant is spent. Nothing is stored, and the device sends it again. |

A per-op code is in the `errors` of a `SyncOperationResult` and is not an HTTP failure, so no HTTP status belongs to it. Settled by the session on 20 December 2026 (LUM-49).

## Open questions

Each question and its proposed answer are in [questions.md](questions.md). The proposed answer is written into the schema or rule it affects, marked `Proposal`.

| Local id | Row in questions.md |
|---|---|
| O7 | O7 |
| O1 | O1.SYN |
| 5 | 5 |
| O4 | O4 |
| O6 | O6 |
| Q21 | Q21 |
| 18 | 18 |
| 16 | 3, 16, 26 |
| 22 | 22 and `lumio-web` O3 |
| N1 | C10, C67 |
| N2 | C20 |
| N3 | C60 |
| N4 | C68 |
| Selling settings N11 | C97 |
| N13 | C106 |
| N6 | C29 |
| N7 | C49 |
| N8 | C69 |
| N9 | 12 |
| N10 | C83 |
| N11 | C84 |
| N12 | C85 and 20 |
| Stock: modifier ingredient deltas | C62 |
| Stock: offline stock writes | C13 |
| Outbox after a new enrolment | C115 |
| Push result flags | C117 |
