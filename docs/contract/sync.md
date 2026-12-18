# Offline selling and sync contract draft

Design draft for the owner. No code. Path prefix `/api` follows team item 22 (working default, the owner still decides it with `lumio-web` O3). Error codes use block `20` (sync), for the operation envelope only: payload rules use the codes of the area that owns the payload. Block 10 (shared), block 11 (auth) and block 17 (devices) are not defined here. Tag is `sync`, lowercase kebab-case.

## Scope

- The cashier device syncs through a custom operation log in this API on the one VM. No PowerSync. Basis: owner decision Q15, 11 December 2026. The protocol details below are proposals from the assessments in `docs/research/sync.md`, so they wait on O1.
- Two routes carry all of it. `pushOperations` uploads the device outbox as ordered, idempotent operations with a result per operation. `pullChanges` downloads reference data by a gap-free cursor. The web back office does not sync (online-only). Basis: client-needs "Sync", Q15, proposal for the route shape.
- Release 1 operation types: `sale.create`, `shift.open`, `shift.close`, `cash_movement.create`, `staff_lock.report`. Refunds, catalogue edits and staff management are online-only (owner decision of 10 December 2026), so they are not operations. A refund is an HTTP call made online by the back office or by the cashier app (owner decision of 18 December 2026, `createRefund` in the sales area), never an operation in the log. Stock writes (goods in, waste, counts) are not operations in this draft either. Whether a device may do any of them offline is an open question of the stock area. Basis: Q13, proposal for the type list.
- A sale is a fact that already happened. Ingest never drops one, and a sale a customer paid for must reach the reports. Only an op the server cannot read (`E-200002`, `E-200003`) is quarantined and its sequence acknowledged. Every other payload problem is accepted and flagged (`SaleFlag`, sales area). Basis: `sync.md` assessment, safe-build rules 1 and 2. Quarantine as a mechanism is a proposal (O1, N2).
- A device sells offline for up to 7 days and then locks. The server stamps `serverTime` and `offlineLockAt` on every sync response, and any call to a sync route counts as contact, a throttled one included. Basis: Q13, client-needs "Push" and "Server time", team item 5.
- Selling is blocked for a revoked device, a device past the lock and a tenant in `read_only`. Upload of sales that already happened is not blocked. Basis: Q4b (read-only blocks selling, reports stay), client-needs "Pushes from blocked devices" (assessment). Which other operation types a blocked device may push is O7. A revoked device credential is accepted by `pushOperations` only and gets 403 on every other route.
- Sale payload carries the line snapshots (name, list price, applied price, modifiers with their ingredient deltas, note, discounts with reason and beneficiary, tax rate, position, line total), the price mode that applied, tax and tenders with an optional reference number. Basis: client-needs "Sale line snapshots" and "Tenders", Q8, owner decisions of 11 and 17 December 2026 on discounts. Money follows team item 18. The sales area reads these field names and adds only server fields.
- Each tenant has one switch for whether item prices include PBJT (owner decision of 18 December 2026, selling settings). The device bills with the setting it last pulled and records the mode that applied in `SaleCreatePayload.isTaxInclusive`, also when the sale has no tax line. The server stores it as sent and never reads the current switch at ingest, so a later change of the switch does not change a sale that exists.
- The device makes the short daily order number and the receipt number. The server stores them and uses neither as a key. Basis: owner decision of 11 December 2026 (queue number), client-needs "Order and receipt numbers" (scheme is assessment).
- Quarantine review and a minimum client version per app are open questions (N2, N10). This draft designs no operation for either.

Conventions used below. Ids are UUIDs made on the device (format is a proposal, see N7). Instants are RFC 3339 UTC `date-time`. Money is a whole-rupiah JSON integer with `format: int64`. A fraction (quantity, tax rate, discount percent) is a decimal string (team item 18). Enum values are snake_case. Booleans read as `isX` or `hasX`. All responses are the envelope with data in `result`. The `deviceId`, `outletId` and `tenantId` of every operation come from the device credential, never from the body, so a device cannot write to another outlet.

## Resources

### Enums

| Enum | Values and meaning |
|---|---|
| `SyncOperationType` | `sale.create` a paid sale. `shift.open` a shift opened on the device. `shift.close` a shift closed. `cash_movement.create` a cash in or out inside a shift. `staff_lock.report` a staff PIN profile was locked on the device. |
| `SyncOperationStatus` | `applied` stored now. A problem flagged on the stored sale or shift does not change the status. `duplicate` stored by an earlier push, nothing changed. `quarantined` the server cannot read the op (`E-200002`, `E-200003`), stored aside, sequence acknowledged, never re-send. `not_processed` skipped, re-send it. |
| `SyncEntityType` | `outlet` the outlet pull entity, which holds the tenders the outlet accepts and the tenant's `isTaxInclusive` switch. `category`, `item`, `modifier_group`, `modifier` catalogue. `discount` a preset discount a manager created. `role` a role snapshot with its version. `staff_profile` a staff member who works in the outlet. `cash_refund` a cash-out movement the server wrote for a refund in a shift of this device (proposal, N13). |
| `SyncChangeAction` | `upsert` the record exists, its body field holds its full current state. `delete` the record is gone for this device (deleted, made unavailable, archived, or the device lost access), all body fields are null. |
| `TenderKind` | `cash`, `edc_card`, `edc_qris`, `static_qris`, `bank_transfer`. The five tenders of the owner decision. A tenant renames them and may add more tenders of these kinds. |
| `DiscountKind` | `percent` a percent in `percent`, amount computed on the device. `amount` a fixed rupiah amount. |
| `DiscountScope` | `line` applies to one line. `order` applies to the whole order and is split across lines. |
| `DiscountOrigin` | `preset` a discount a manager created and the cashier picked. `manual` a discount typed by staff whose role has the manual discount permission. |
| `TaxType` | `pbjt` regional restaurant tax. PPN is added later without a new enum change on existing clients. |
| `SyncDeviceStatus` | `active` the device may sync and sell. `revoked` a manager revoked it. It may push its queue, then must wipe local data. |
| `StaffLockEvent` | `timed_lock` the timed lock began. `hard_lock` the hard lock began, a manager must release it online. Counts are team item 16. |

The subscription state is not an enum here. `SyncDeviceState` embeds `SubscriptionStatus` of the billing area.

### SyncPushRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `deviceEpoch` | string | required | 1 to 64 chars | Epoch the server issued at enrolment or reset. A stale value gets 409. |
| `clientVersion` | string | required | 1 to 32 chars | App version, for the minimum-version check (N10). |
| `operations` | array of `SyncOperation` | required | 0 to 50 items (proposal, item 5) | Ops in ascending `sequence`, contiguous. An empty array is a contact ping and the drain confirmation of a revoked device. |
| `pendingOperationCount` | integer int32 | required | minimum 0 | How many ops stay in the outbox after this request. 0 means the device holds nothing unsent. The server keeps `lastSyncAt` of the device as the time of the last push that sent 0. Proposal. |

### SyncOperation

One flat schema for every operation type, with no `oneOf`, because the Kotlin generator does not support it (client-needs "OpenAPI shape"). The choice is a team question (N11). The server reads an unknown `type` leniently and answers it with a per-operation `quarantined` result, not a 400 for the whole batch.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | unique per tenant | Op id made on the device. First idempotency key. |
| `sequence` | integer int64 | required | minimum 1 | Per-device, per-epoch counter, gap-free, assigned when the op is queued, never reused. Second idempotency key with the device. |
| `type` | `SyncOperationType` | required | | Says which payload field below is filled. |
| `version` | integer int32 | required | minimum 1 | Payload version. Release 1 is 1. The server keeps accepting older versions. |
| `createdAt` | date-time | required | | Device clock when queued. Informational. The server also stores `receivedAt` and never trusts this for ordering. |
| `saleCreate` | `SaleCreatePayload` | nullable | filled only when `type` is `sale.create` | Sale. |
| `shiftOpen` | `ShiftOpenPayload` | nullable | filled only when `type` is `shift.open` | Shift opened. |
| `shiftClose` | `ShiftClosePayload` | nullable | filled only when `type` is `shift.close` | Shift closed. |
| `cashMovementCreate` | `CashMovementCreatePayload` | nullable | filled only when `type` is `cash_movement.create` | Pay-in or pay-out. |
| `staffLockReport` | `StaffLockReportPayload` | nullable | filled only when `type` is `staff_lock.report` | Profile lock. |

Exactly one payload field is non-null, the one that matches `type`. A mismatch is a `quarantined` result with `E-200003`.

### SaleCreatePayload

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | unique per tenant | Sale id. |
| `shiftId` | uuid | required | a shift opened by `shift.open` on this device | Shift the sale belongs to. |
| `staffId` | uuid | required | a staff member of the tenant | Who rang the sale. |
| `soldAt` | date-time | required | | Instant of payment on the device. The server derives the business date from it in the outlet zone and cut-off, once at ingest. |
| `orderNumber` | string | required | 1 to 16 chars | Short daily number such as `A-017`, a device letter plus the device's own daily sequence. Display only, not unique. |
| `receiptNumber` | string | required | 1 to 32 chars | Unique per device, built from the device code and a per-device counter. |
| `orderNote` | string | nullable | max 500 | Free text for the whole order. |
| `lines` | array of `SaleLine` | required | 1 to 200 items | Sold lines. |
| `isTaxInclusive` | boolean | required | | The price mode the device billed with: true when item prices already contained PBJT, false when PBJT was added on top. A copy of the tenant switch `isTaxInclusive` at the time of sale, set also when `taxes` is empty. Decided: owner, 18 December 2026. It never changes after the sale. |
| `taxes` | array of `SaleTax` | required | 0 to 4 items | Tax for the bill, rounded per bill. Empty when the outlet charges none. |
| `itemsAmount` | integer int64 | required | minimum 0 | Sum of `lineAmount`. |
| `discountAmount` | integer int64 | required | minimum 0 | Sum of every line's discount allocation. |
| `taxAmount` | integer int64 | required | minimum 0 | Sum of `taxes[].amount`. |
| `totalAmount` | integer int64 | required | minimum 0 | What the customer owes. |
| `tenders` | array of `SaleTender` | required | 1 to 5 items | How it was paid. More than one is a split payment. Whether it exists and the limit wait on N6. |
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
| `quantity` | string decimal | required | `^[0-9]{1,7}(\.[0-9]{1,3})?$`, above 0 | Units sold, up to 3 decimals as stock and catalogue. A string (item 18). Whether weighed items exist is open in the catalogue area. |
| `listUnitPrice` | integer int64 | required | minimum 0 | Catalogue price at the time of sale. There is one price per item (11 December 2026 decision). |
| `appliedUnitPrice` | integer int64 | required | minimum 0 | Unit price charged before discounts and modifiers. Equal to the list price in release 1, because price levels are not in release 1. |
| `modifiers` | array of `SaleLineModifier` | required | 0 to 20 items | Chosen modifiers. |
| `note` | string | nullable | max 200 | Line note. |
| `taxRatePercent` | string decimal | nullable | `^[0-9]{1,2}(\.[0-9]{1,2})?$` | Tax rate snapshot for the line. Null, and the line's tax is 0, when the item's `isTaxed` was false at the time of sale (decided 18 December 2026), so the line keeps its own answer if the flag changes later. |
| `lineAmount` | integer int64 | required | minimum 0 | (`appliedUnitPrice` plus modifier price changes) times `quantity`, before discounts. Rounding rule is open (item 18). |
| `discounts` | array of `SaleLineDiscount` | required | 0 to 5 items | Discount allocations on this line. |
| `netAmount` | integer int64 | required | minimum 0 | `lineAmount` minus the discount allocations. |
| `totalAmount` | integer int64 | required | minimum 0 | Amount charged for this line: `netAmount` plus the line's share of tax when the sale's `isTaxInclusive` is false, and equal to `netAmount` when it is true. A line with `taxRatePercent` null has no tax share, so its `totalAmount` equals `netAmount` in both modes. The sales area prorates refunds from it. An order discount is split across all lines, and the tax across the taxed lines, in proportion to each line's `netAmount`, rounded half up, and the last line takes the remainder (proposal, selling settings N11, C97). |

The cost snapshot is not sent. Moving-average cost exists only on the server, which stamps it on the line when it writes the stock ledger.

### SaleLineModifier

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `modifierId` | uuid | required | | Catalogue modifier. The catalogue archives and never deletes, so the id always resolves. |
| `modifierGroupId` | uuid | required | | Its group. |
| `name` | string | required | 1 to 120 | Name at the time of sale. |
| `priceDelta` | integer int64 | required | may be negative | Price change per unit of the line. A drink size is a modifier or a separate item (O4). |
| `ingredientDeltas` | array of `IngredientQuantity` | required | 0 to 20 items | Copy of the ingredient deltas of the option, as the device held them at the sale. A negative `quantity` removes an ingredient. Empty means no stock effect. Stock reads these, never the current catalogue. Proposal (C62). |

### SaleLineDiscount

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `applicationId` | uuid | required | | Shared by every line that carries a share of one order discount. For a line discount it is unique to it. |
| `discountId` | uuid | nullable | | The preset a manager created. Null for a manual discount. |
| `name` | string | required | 1 to 120 | Name at the time of sale. |
| `kind` | `DiscountKind` | required | | How it was computed. |
| `scope` | `DiscountScope` | required | | Line or order. |
| `origin` | `DiscountOrigin` | required | | Preset or manual. A manual discount needs the permission `sales.manual-discount` (name is a proposal, roles PRD LUM-A-32), which the Cashier role lacks. The device enforces it offline. |
| `percent` | string decimal | nullable | `^[0-9]{1,3}(\.[0-9]{1,2})?$` | Percent when `kind` is `percent`. |
| `amount` | integer int64 | required | minimum 0 | Rupiah allocated to this line. No ceiling (decision of 17 December 2026). |
| `reason` | string | nullable | max 200 | Reason text. |
| `beneficiaryStaffId` | uuid | nullable | | Staff member who gets an employee discount. Rules are O6. |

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

### Shift and cash payloads

Fields are those of the shifts area, copied here. The shifts area owns them and the device sends no field that area does not define.

`ShiftOpenPayload`, for `shift.open`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `shiftId` | uuid | required | unique per tenant | Id made on the device. Sales name it. |
| `openedAt` | date-time | required | device clock | When opened. |
| `openedByStaffId` | uuid | required | | Staff member who opened. |
| `openingFloat` | integer int64 | required | minimum 0 | Cash in the drawer. |

`ShiftClosePayload`, for `shift.close`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `shiftId` | uuid | required | | Shift to close. |
| `closedAt` | date-time | required | device clock | When closed. |
| `closedByStaffId` | uuid | required | | Staff member who closed. |
| `countedCash` | integer int64 | required | minimum 0 | Cash counted. |

`CashMovementCreatePayload`, for `cash_movement.create`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `movementId` | uuid | required | unique per tenant | Id made on the device. |
| `shiftId` | uuid | required | | Shift of the movement. |
| `kind` | `CashMovementKind` | required | `pay_in` or `pay_out` only | Direction. The enum is the shifts area's. |
| `amount` | integer int64 | required | minimum 1 | Amount. |
| `note` | string | required | 1 to 200 chars | Reason. |
| `createdAt` | date-time | required | device clock | When made. |
| `createdByStaffId` | uuid | required | | Staff member signed in. |

### StaffLockReportPayload

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Event id. |
| `staffId` | uuid | required | | Locked profile. |
| `event` | `StaffLockEvent` | required | | `timed_lock` or `hard_lock`. |
| `failedAttempts` | integer int32 | required | 1 to 10 | Wrong PINs counted on this device. |
| `occurredAt` | date-time | required | | Device instant. |

On a `hard_lock` the server locks the profile for every device of the staff member's outlets and sends the lock in the next pull of `staff_profile` (item 16).

### SyncPushResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `results` | array of `SyncOperationResult` | required | one per request op, same order | Outcome of each op. |
| `lastAckedSequence` | integer int64 | required | minimum 0 | Highest sequence of this epoch the server holds as processed: applied, duplicate or quarantined. |
| `serverTime` | date-time | required | | Server clock at the time of the answer. |
| `deviceState` | `SyncDeviceState` | required | | State the device must obey. |

### SyncOperationResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Op id echoed. |
| `sequence` | integer int64 | required | | Sequence echoed. |
| `status` | `SyncOperationStatus` | required | | See the enum. The device deletes the outbox row on `applied` and `duplicate`, parks it on `quarantined`, keeps it on `not_processed`. |
| `errors` | array of `SyncOperationError` | required | empty unless `quarantined`, `not_processed`, or `applied` with a flagged problem | Reasons. For a flagged problem the code names the flag reason of the owning area (sales area for a sale), and the op stays `applied`. |

### SyncOperationError

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `field` | string | required | | Dot path inside the op such as `saleCreate.lines.0.quantity`, or `_root` (item 19). |
| `code` | string | required | `^E-[0-9]{6}$` | Stable code of any area, `E-<dd><nnnn>`. A sale payload rule uses the sales area's code, a shift payload rule the shifts area's code. A shifts area code (`E-150010`, `E-150011`) is a flag reason of an accepted op, not a refusal. |
| `message` | string | required | | English text for developers. |

### SyncDeviceState

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `SyncDeviceStatus` | required | | `revoked` means: finish pushing, then wipe local data. |
| `subscription` | `SubscriptionStatus` | required | | Embedded as the billing area defines it, with its own `sellingAllowed`. No price and no payment link. |
| `deviceSellingAllowed` | boolean | required | | False when the device is revoked or `subscription.sellingAllowed` is false. |
| `offlineLockAt` | date-time | required | | `lastContactAt` plus 7 days. The device locks selling at this instant on its monotonic clock, not on its wall clock. |
| `minClientVersion` | string | required | | Lowest app version the server asks for. Per app is N10. |
| `updateRequired` | boolean | required | | True when `clientVersion` is below `minClientVersion`. Sync still works. `updateRequired` never blocks selling: `deviceSellingAllowed` ignores it. |

### SyncPullRequest

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `deviceEpoch` | string | required | 1 to 64 chars | As in the push. |
| `clientVersion` | string | required | 1 to 32 chars | As in the push. |
| `cursor` | string | nullable | opaque, max 512 | The `nextCursor` of the last page applied. Null for the first sync. |
| `limit` | integer int32 | optional | 1 to 500, default 200 (proposal) | Max changes per page. |

### SyncPullResult

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `reset` | boolean | required | | True when the device must delete all local reference data before applying `changes`. Sent for a null cursor, a cursor older than the tombstone horizon (30 days), an unknown or malformed cursor, and a server restore. |
| `changes` | array of `SyncPullChange` | required | 0 to `limit` | Latest state per record changed after the cursor. |
| `nextCursor` | string | required | opaque | Store it in the same local transaction as `changes`. |
| `hasMore` | boolean | required | | True when another page follows. Keep pulling until false. |
| `serverTime` | date-time | required | | As in the push. |
| `deviceState` | `SyncDeviceState` | required | | As in the push. |

`nextCursor` and `hasMore` sit in `result`, not in `meta`, because the page also carries `reset` and `deviceState`. That is a team question (N12).

### SyncPullChange

One flat schema, with no `oneOf` (N11).

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `entity` | `SyncEntityType` | required | | Says which body field below is filled. |
| `action` | `SyncChangeAction` | required | | Upsert or delete. |
| `id` | uuid | required | | Record id. |
| `version` | integer int64 | required | | Per-tenant change counter value that stamped this record. Increases with every write. |
| `outlet` | `DeviceOutletConfig` | nullable | filled when `entity` is `outlet` and `action` is `upsert` | Outlet pull entity. |
| `category` | object of the catalogue area | nullable | filled when `entity` is `category` and `action` is `upsert` | Category. |
| `item` | object of the catalogue area | nullable | filled when `entity` is `item` and `action` is `upsert` | Item, with `isStocked` and `currentRecipeVersionId`. |
| `modifierGroup` | object of the catalogue area | nullable | filled when `entity` is `modifier_group` and `action` is `upsert` | Modifier group. |
| `modifier` | object of the catalogue area | nullable | filled when `entity` is `modifier` and `action` is `upsert` | Modifier. |
| `discount` | object of the selling settings area | nullable | filled when `entity` is `discount` and `action` is `upsert` | Preset discount. |
| `role` | object of the roles area | nullable | filled when `entity` is `role` and `action` is `upsert` | Permission snapshot and role version. |
| `staffProfile` | object of the staff area | nullable | filled when `entity` is `staff_profile` and `action` is `upsert` | Name, role, PIN verifier and lock state (items 16 and 17). |
| `cashRefund` | `CashMovement` of the shifts area | nullable | filled when `entity` is `cash_refund` and `action` is `upsert` | A `cash_refund` movement written for a shift of this device. Proposal, N13. |

Every body field is null when `action` is `delete`. Sales are never pulled.

### DeviceOutletConfig

What the till bills and prints with, read from the outlet pull entity. Proposal, built from what the selling settings area says the device needs. The outlets PRD (LUM-A-34) owns the outlet itself. Its other fields that the till needs, such as the outlet name, time zone and the device code letter, are added by the outlets area and are not defined here.

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `pbjtRate` | string decimal | required | `^[0-9]{1,2}(\.[0-9]{1,2})?$` | PBJT percent that applies to the outlet: the outlet override, or else the tenant rate. |
| `isTaxInclusive` | boolean | required | | The tenant switch of the bill settings. No outlet overrides it. |
| `headerText` | string | nullable | max 300 | Receipt header. Null prints nothing. |
| `footerText` | string | nullable | max 300 | Receipt footer. Null prints nothing. |
| `paperWidth` | string | required | `mm58` or `mm80` | Paper width of the outlet's receipt printer, as `PaperWidth` of the selling settings area. |
| `orderTicketEnabled` | boolean | required | | Whether the order ticket prints as a second slip. |
| `tenders` | array of `DeviceTender` | required | active tenders only, in cashier order | Tenders the outlet accepts. A tender turned off leaves this list. |
| `printers` | array of `DevicePrinter` | required | | Printer records of the pulling device, as the selling settings area defines them. |

`DeviceTender`:

| Field | Type | Required | Constraints | Meaning |
|---|---|---|---|---|
| `id` | uuid | required | | Tender id. Sales name it in `SaleTender.tenderId`. |
| `kind` | `TenderKind` | required | | Kind of tender. |
| `name` | string | required | 1 to 40 | Label the cashier sees, as `Tender.name` of the selling settings area. |

## Operations

### pushOperations

- Method and path: `POST /api/sync/push`
- Tag: `sync`
- Caller: cashier device.
- Auth and permission: device credential (bearer token bound to the device, issued by device enrolment). No role permission: staff permissions are checked on the device when the op is made (`sales.sell` to sell, `sales.manual-discount` for a manual discount, names are proposals, roles PRD LUM-A-32). Whether the server re-checks them at ingest is N1. A revoked credential is accepted here only.
- Request: body `SyncPushRequest`. Header `x-request-id`.
- Response: 200, `result` is `SyncPushResult`. No paging: the device pages by sending batches of at most 50 ops until its outbox is empty.
- Errors:
  - 401, 403: device credential codes of the auth and devices areas (blocks 11 and 17). A revoked device is not refused here, see Rules.
  - 409 `E-200001`: `deviceEpoch` is stale, so the device was reset or enrolled again. Nothing is applied. The device stops and asks for a new enrolment. Its outbox is kept, see Rules.
  - 413: shared block 10 code, not assigned yet. Body over the push limit (proposal 1 MiB).
  - 400: shared block 10 code, not assigned yet. Batch invalid: more than 50 ops, sequences not strictly ascending, an op id repeated in the batch. Field names point at the cause.
  - 429: shared block 10 code, not assigned yet. Push budget exceeded. `Retry-After` header and `meta.retryAfterSeconds`. Counts as contact.
  - 500 `E-100001`, 503 `E-100004`: shared. Nothing after the last committed op is applied. Committed ops answer `duplicate` on retry.
- Rules:
  - Idempotency (proposal, `sync.md` rules 1 and 8): an op is known by `id` and by (device, epoch, `sequence`). The server stores a SHA-256 of the canonical JSON (RFC 8785) of `type`, `version` and the filled payload. Same keys and same hash gives `duplicate`. Same (device, epoch, `sequence`) with another hash, or same `id` with another hash, gives `quarantined` with `E-200004` and raises an alert (clone or restored device).
  - Stale epoch (`E-200001`): the outbox survives a new enrolment. The device queues every unacknowledged op again under the new epoch, with new sequences and the same op ids. An op id the server already holds with the same content hash answers `duplicate`, so nothing is stored twice. Only the same id with another hash is `E-200004`.
  - Order: the server takes ops in `sequence` order and expects `lastAckedSequence + 1` next. Sequences at or below `lastAckedSequence` are `duplicate`. A gap stops processing: the op after the gap and all later ops get `not_processed` with `E-200005`. A device that lost ops cannot move on until it fills the gap, so it must never skip a sequence.
  - Transaction (proposal, rule 1): each op is applied and acknowledged in its own transaction with `app.tenant` set first, so row-level security holds. One bad op never rolls back the others. The `lastAckedSequence` row moves in the same transaction as the data.
  - Quarantine (proposal, rule 2): an op is quarantined only for `E-200002` (unsupported type or version) and `E-200003` (payload shape invalid or payload field does not match `type`). It is stored verbatim in a quarantine table, its sequence is acknowledged, its result is `quarantined`. An alert is logged for every quarantine (item 11). Who resolves it is N2. A quarantined op is not in reports until resolved, and the day-close report counts it (`quarantinedOperationCount`, shifts area).
  - Flags (proposal, C10, C67, C68): every other payload problem is accepted and flagged, and the result is `applied`. A sale gets `flags` of `SaleFlag` (sales area): `unknown_reference` (unknown item, tender, staff member or shift, with the reason codes `E-400009`, `E-400010`, `E-400011` and `E-150010`), `receipt_number_reused` (`E-400012`), `totals_mismatch` (`E-400013`), `staff_lacked_permission` and `clock_out_of_range` (no code). Whether totals and permissions are checked at all is N1.
  - A `shift.open` is never quarantined for a payload problem, so the sales of its shift are never held back.
  - What ingest does not reject: a sale is never refused because the shift is closed, the subscription lapsed, the device is past 7 days, the clock looks wrong, the catalogue changed since or an item was archived. The server accepts the device's prices as facts and never recomputes them. Dates: `soldAt` gives the business date in the outlet zone and cut-off. The clock rule is N4.
  - `sale.create` effects: writes sale, lines, modifiers, discounts, taxes and tenders. Stock effects are owned by the stock area: an item with a recipe deducts its ingredients by `recipeVersionId`, a stocked item with no recipe deducts itself. The server stamps moving-average cost on the lines, flags negative stock and never rejects for it (Q20). Uniqueness uses the device and its sequence, never the business date.
  - `shift.open`, `shift.close` and `cash_movement.create` effects are defined by the shifts area. They need an earlier `shift.open` of the same device, which the sequence order guarantees. A second `shift.open` on a device, and a close or movement that arrives after a back-office force close, are accepted and flagged, never quarantined, so no cash fact and no sale that names the shift is lost. A payload problem in these ops is flagged by the shifts area and is not a reason to quarantine. The shifts area codes `E-150010` and `E-150011` have no HTTP status and refuse nothing. Each is the reason behind a flag of an op that ingest accepted, reported as the `code` of a `SyncOperationError` in an `applied` result.
  - `staff_lock.report`: a `hard_lock` locks the profile on every device of the staff member (item 16).
  - Contact: the server stores `lastContactAt` for the device on every authenticated call, including one that is then answered 429, and `offlineLockAt` is that time plus 7 days. The rate limiter must run after authentication and after this write (item 5).
  - Budget (item 5 working default, numbers are a proposal to settle by the 7-day load test): at most 50 ops and 1 MiB per request, one request in flight per device, ingest concurrency 1 to 2 across the API. A 7-day backlog of about 3,500 sales then drains in about 70 requests.
  - Blocked devices (revoked, past the 7-day lock, tenant `read_only`): a `sale.create` that already happened is accepted (client-needs assessment). What else they may push is O7. Option A of O7 (close the shift and print reports allowed) would have the server accept every op type, so the open shift can be closed. Option B (the shift stays open until the block lifts) would have it accept sales only. The draft builds neither and waits on O7. A revoked device gets `deviceState.status = revoked`. It may push until it sends an empty batch after its outbox is empty, or for 7 days after revocation, whichever is first. Then its credential stops working (N8). Until then the credential is accepted by this route only and every other route answers 403, so a revoked device cannot read. The shared read-only refusal of block 10 applies to back-office writes only and never to these routes. Reports and export stay available through the web.
  - Minimum client version (proposal, rule 6): a device below `minClientVersion` gets `updateRequired: true` and its push is still accepted, old op versions included. `updateRequired` never blocks selling. Per app is N10.
- Status: Proposal. Waits on O1 (protocol details are assessments), O7, N1, N11 and team item 5 (numbers). The 7-day offline rule, the custom op log and the stock-at-payment rule beneath it are Decided (Q13, Q15, Q20).

### pullChanges

- Method and path: `POST /api/sync/pull`. POST, not GET, so it can stamp contact and carry the epoch and version, and because no GET changes state (item 23). The action-style path is N12.
- Tag: `sync`
- Caller: cashier device.
- Auth and permission: device credential. No role permission.
- Request: body `SyncPullRequest`. Header `x-request-id`.
- Response: 200, `result` is `SyncPullResult`. The cursor is its own paging style and not the offset list paging of item 20 (item 20 says the pull cursor is a separate matter). `hasMore` and `nextCursor` sit in `result` (N12).
- Errors:
  - 401: device credential code of the auth and devices areas (blocks 11 and 17).
  - 403: device credential code for a revoked device. A revoked device gets no data. It uses `pushOperations`.
  - 409 `E-200001`: stale `deviceEpoch`.
  - 400: shared block 10 code, not assigned yet. `limit` out of range.
  - 429: shared block 10 code, not assigned yet. Budget exceeded. Counts as contact.
  - 500 `E-100001`, 503 `E-100004`: shared.
- Rules:
  - Gap-free cursor (proposal, rule 3): every write to reference data runs `UPDATE tenant_change_seq SET v = v + 1 WHERE tenant_id = $1 RETURNING v` as its last statement and stamps the changed rows with `v`. The row lock is held to commit, so a pull for `v` above the cursor never skips a row. The cursor encodes the last `v` and is opaque to clients. This counter orders every pulled change. Never `updated_at` alone.
  - Content: the latest state of each record changed after the cursor and visible to this device (its tenant and outlet), coalesced. A record created and deleted inside the window arrives as one `delete`.
  - Lost access is a delete and new access is an upsert (proposal, rule 5): an item made unavailable in the outlet, and a staff member removed from the outlet arrive as `delete`. A tender turned off arrives as an `upsert` of the outlet, because tenders travel inside it. A device moved to another outlet gets `reset: true`.
  - Tombstones are kept at least 30 days, longer than the 7-day lock plus a margin (rule 4). An older cursor gets `reset: true` and the first page of a full download.
  - Full download: a null or reset cursor pages through a snapshot fixed at the first page, then continues with changes after that point. The device deletes its reference data when it sees `reset: true`, applies each page in one local transaction together with `nextCursor`, and keeps pulling while `hasMore`.
  - A device sells while pulling and must tolerate any order of changes inside one page.
  - Role snapshot: `role` records carry the version so permission checks work offline.
  - Server time, lock and state: `serverTime`, `offlineLockAt` and the subscription status come on every page. Whether the lock value is a signed lease is N3.
  - A below-minimum client gets `updateRequired: true`, and the server may answer with no changes when it cannot serialise the new entities for the old version (assessment).
  - Locked or read-only: a device past its lock, and a device of a `read_only` tenant, may pull. This is how a locked device learns it is unlocked and a lapsed tenant learns it paid. A pull counts as contact.
  - Sales are pushed only. A device does not receive another device's sales in release 1.
  - Refunds are not operations. A refund is an online HTTP call (sales area), so the device never queues one. The device does not pull refunds either. The one effect it needs is cash out of its own shift, which arrives as a `cash_refund` change (proposal, N13), so a refund made in the back office reaches the device at its next pull and its expected cash and printed close slip include it. A device that refunds must push its outbox first, so the sale and the shift exist on the server.
- Status: Proposal. Waits on O1, N11, N12. Cursor design, tombstones and reset are assessments of `sync.md`. Catalogue, staff and role bodies wait on their own areas.

## Error codes (block 20)

Operation envelope only. Shared cases (bad body, 413, 429) use block 10 codes that are not assigned yet. Payload rules use the owning area's codes.

| Code | Status | Where | Meaning |
|---|---|---|---|
| `E-200001` | 409 | push, pull | Device epoch stale. |
| `E-200002` | per op | push | Unsupported op type or version. |
| `E-200003` | per op | push | Payload shape invalid, or the filled payload field does not match `type`. |
| `E-200004` | per op | push | Same sequence in one epoch, or same op id, seen with different content. |
| `E-200005` | per op | push | Not processed because of a sequence gap. |

## Open questions

| Id | Question | Who decides | Waits |
|---|---|---|---|
| O7 | What happens to an open shift when selling is blocked? Option A: the device may close the shift and print reports, and the server accepts every op type from a blocked device. Option B: the shift stays open until the block lifts. | Owner | `pushOperations` blocked-device rule |
| O1 | Review of the sync first slice: op types, quarantine, reset, 30-day tombstones. | Owner | both operations |
| 5 | Numbers of the push budget (50 ops, 1 MiB, one in flight, concurrency 1 to 2) and the 7-day load test. | Team | `pushOperations` |
| O4 | Is a drink size a modifier or a separate item? Draft treats it as a modifier with `priceDelta`. | Owner | `SaleLineModifier` |
| O6 | Employee discount rules. Draft has `beneficiaryStaffId` on a discount. | Owner | `SaleLineDiscount` |
| Q21 | The bill calculation order, and whether release 1 has cash rounding (the draft says no, so the sale has no rounding field). Draft has tax per bill after discounts and a per-line `totalAmount`. | Owner | `SaleCreatePayload`, `SaleTax`, `SaleLine.totalAmount` |
| 18 | Rounding rule for percent discounts and `lineAmount`. | Team | money fields of a sale |
| 16 | Wrong-PIN counts and release. Draft carries the lock as `staff_lock.report`. | Team | `StaffLockReportPayload` |
| 22 | Path prefix `/api`. | Team, owner with `lumio-web` O3 | both operations |
| new N1 | Does ingest verify sale arithmetic and the staff role permission? Proposal: it checks both and only flags a mismatch (`totals_mismatch`, `staff_lacked_permission`), never quarantines (C10, C67). | Team (permission part also the owner, see the shifts area) | totals and permission checks at ingest |
| new N2 | Who sees and resolves a quarantined op: platform staff only, or a list in the back office? No operation is designed for it. | Owner | quarantine, a possible back-office route |
| new N3 | Is `offlineLockAt` a plain value or a signed lease, and does any contact lift the lock or only a pull? | Team | `SyncDeviceState`, device lock |
| new N4 | Clock rule for `soldAt`: accept always, or clamp a time in the future or older than the lock? | Team | business date at ingest |
| Selling settings N11 | How tax is split across lines (the taxed ones only). Owned by the selling settings area. The tax-inclusive switch itself is decided (18 December 2026). | Owner to confirm | `SaleLine.totalAmount` |
| new N13 | How does a device learn of a cash refund taken from its shift, whether the back office or the device itself made the refund? Proposal: the pull carries a `cash_refund` entity per such movement, upsert only. | Team | `SyncEntityType`, `SyncPullChange` |
| new N6 | Is a split payment (several tenders on one sale) in release 1? Draft allows up to 5 tenders. | Owner | `SaleTender` |
| new N7 | Id format: UUID v4 or v7. | Team | all ids |
| new N8 | How long does a revoked device's credential still work for push, and does revoke wipe only after a final empty push? | Team | revoked push rule |
| new N9 | Retention window N of acknowledged ops on devices after a server restore (`stack.md` leaves N unset). | Team | op retention on device |
| new N10 | Minimum client version per app: one value for each app (cashier Android, owner Android, desktop) or one for all, who sets it, and how a request names its app. No operation is designed. | Team | `minClientVersion`, `updateRequired`, `clientVersion` |
| new N11 | Flat operation and change schemas (one schema, a `type` or `entity` enum, one nullable body field each) instead of `oneOf`, because the Kotlin generator does not support `oneOf`. | Team | `SyncOperation`, `SyncPullChange` |
| new N12 | Allow action-style paths (`POST /sync/push`, `POST /sync/pull`), and keep `nextCursor` and `hasMore` in `result` for the pull rather than `meta`. | Team | both operations |
| Stock | Modifier ingredient deltas: proposal is a snapshot on the sale line, so a late sync does not use changed deltas (C62). Tied to the catalogue question N4. Owned by the stock area. | Team | `SaleLineModifier.ingredientDeltas` |
| Stock | Which stock writes (waste, counts, goods in) a device may do offline, and so whether any becomes an operation. Owned by the stock area. | Owner | the list of operation types |

## Overlaps

- Device enrolment and refresh: `deviceEpoch`, the device code letter used in order and receipt numbers, device `revoked` state, `lastContactAt` and the 7-day lock, the 401 and 403 codes.
- Staff and PINs: `staff_profile` pull records with verifier and lock state, `staff_lock.report`.
- Roles: the `role` snapshot with its version.
- Catalogue: `category`, `item`, `modifier_group`, `modifier` (with `ingredientDeltas`), `discount` pull records, `isStocked` and `currentRecipeVersionId` on items, discounts that a manager creates.
- Outlets and settings: `DeviceOutletConfig` is the one outlet pull entity, defined in this draft as a proposal. The outlets area owns the outlet itself. It carries the tenant `isTaxInclusive` switch (no outlet override), the PBJT rate that applies to the outlet, receipt settings, the order ticket switch, tenders and printers. Tenders have no separate pull record.
- Shifts: the three shift and cash payloads, the accept-and-flag rules for a second open and for ops after a force close, and any shift resource the web back office reads.
- Stock: the ledger rows, cost stamp and negative-stock flag written by `sale.create`.
- Billing: `SubscriptionStatus` embedded in `SyncDeviceState`, and the read-only rule.
- Sales and refunds: the sale schemas are shared. Sales adds only server fields.
- Reports and day close: business date at ingest, tender totals, reference numbers, last contact per device.
- Refunds: link to the original sale by `id` and `receiptNumber`. Refunds are online-only, are made in the back office or in the cashier app while online (owner decision of 18 December 2026), and are not operations. The shifts area owns the `cash_refund` movement that N13 pulls.
