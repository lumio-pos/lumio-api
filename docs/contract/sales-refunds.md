# Sales reads and refunds contract draft

Draft for the owner to review. No code is written. Paths use the `/api` prefix (team item 22, working default, owner still decides with `lumio-web` O3). Proposed error block for this area: `40`. The orchestrator settles block numbers.

## Scope

- Back office and owner app list and read sales that cashier devices pushed. Sales are created only by sync, so this area has no create, edit or delete of a sale. Basis: sync decision of 11 December 2026 (Q15), sales are immutable facts (`research/sync.md`).
- List filters: outlet, business date range, shift, staff member, tender, order number, receipt number, device and status. Basis: proposal (O1). Paging is a cursor with no total, sorted on the server. Basis: team item 20.
- Sale detail returns the sale with its line snapshots (name, list price, applied price, modifiers, note, discounts with reason and beneficiary, tax, cost), its tenders and its refunds. Basis: `client-needs.md` "Sale line snapshots". Field names are those of the sync push (`sync.md`), plus server fields. Exact fields: proposal (O1, O4, O6).
- Refunds are online-only, linked to the original sale, pay back one tender, move cash in an open shift when the tender is cash, and either return stock or book waste. Basis: Q13 (10 December 2026) and `client-needs.md` "Refunds". The rest of the refund design is a proposal.
- A refund is made in the web back office, and also in the cashier app while the device is online, by a staff member whose role has the refund permission. Basis: owner decision of 18 December 2026 (C25). Both callers use the one operation `createRefund`.
- A cashier device can refund only when it is online, enrolled and not revoked, and only a sale of its own outlet. Basis: owner decision of 18 December 2026 (C25) for where refunds are made and by whom. Proposal (C17): a cash refund on a device also needs an open shift on that device, and the cash leaves that shift. The checks and fields below are proposals (R10, R11).
- A sale that arrives with a problem is listed and flagged (`SaleFlag`), never hidden. Only a quarantined op, which holds no sale, is not listed. Basis: proposal (sync N1, C10, C67, C68).
- A revoked device credential is accepted by `pushOperations` only and gets 403 on every route of this area. Cost fields are null for a device caller. Basis: proposal (O1).
- Who may refund is a role permission. No supervisor approval exists: a role without the permission is refused. Basis: decided on 17 December 2026. Permission names follow `<area>.<action>`: proposal (O1, roles LUM-A-32).
- Proposal (O1): there is no void operation. A sale is created only after payment, so a cart that is cancelled before payment never reaches the server. A void after payment is a refund with a reason. Basis: `research/fnb-and-retail-logic.md` "When stock is deducted, voids and negative stock" (assessment), Q20. LUM-A-32 lists void permissions, so the owner confirms with O1.
- Money is whole rupiah as `int64`, in fields that end in `Amount`. Quantities, costs and rates are decimal strings. Dates are business dates, instants carry an offset. Basis: team items 18 and 21.
- Out of scope: sync push and pull, stock endpoints, shifts and till close, reports and export, tender configuration. Basis: task split.

## Resources

All money fields are JSON integers with `format: int64`, in whole rupiah, unless the table says decimal string. Field names are camelCase.

### Enums

`SaleStatus`

| Value | Meaning |
|---|---|
| `paid` | No line of the sale is refunded. |
| `partially_refunded` | At least one line quantity is refunded and some quantity remains refundable. |
| `refunded` | Every line quantity is refunded. |

`TenderKind`. Shared with tender configuration and the sync push. Field name `kind`.

| Value | Meaning |
|---|---|
| `cash` | Cash. |
| `edc_card` | Card paid on an EDC terminal, confirmed by the cashier. |
| `edc_qris` | QRIS shown on an EDC terminal, confirmed by the cashier. |
| `static_qris` | Static QRIS code of the merchant, confirmed by the cashier. |
| `bank_transfer` | Bank transfer, confirmed by the cashier. |

`DiscountOrigin`

| Value | Meaning |
|---|---|
| `preset` | A discount a manager created and the cashier picked. The employee discount is a preset. |
| `manual` | A discount typed by staff whose role has the manual discount permission, `sales.manual-discount` (name is a proposal, roles PRD LUM-A-32). |

`DiscountScope`

| Value | Meaning |
|---|---|
| `line` | The discount applies to one line. |
| `order` | The discount applies to the whole order. Each line carries its share. |

`DiscountKind`

| Value | Meaning |
|---|---|
| `percent` | A percent of the line amount. The amount in rupiah is already rounded. |
| `amount` | A fixed amount in rupiah. |

`TaxType`

| Value | Meaning |
|---|---|
| `pbjt` | Regional tax on food and drink. PPN is added as a value when a tenant becomes PKP (CLAUDE.md, Fixed). |

`RefundReason`. Proposal (new question R4).

| Value | Meaning |
|---|---|
| `customer_returned` | The customer brought the goods back. |
| `wrong_item` | The wrong item was sold or served. |
| `quality_issue` | The item or drink was spoiled or defective. |
| `cashier_error` | The sale was keyed wrongly. |
| `other` | Any other reason. `note` is then required. |

`SaleFlag`. Proposal (sync N1, C10, C67, C68). Server field. A flag marks a sale that the server accepted and the owner should look at. Each reason code is a block 40 code below, or the shifts area code `E-150010`.

| Value | Meaning |
|---|---|
| `unknown_reference` | The sale names an item, tender, staff member or shift that the server does not know. Reason codes `E-400009`, `E-400010`, `E-400011` and `E-150010`. |
| `receipt_number_reused` | Another sale of this device already uses the receipt number. Reason code `E-400012`. |
| `totals_mismatch` | The totals of the sale do not add up. Reason code `E-400013`. |
| `staff_lacked_permission` | The role of the staff member lacked a permission the sale needed, such as a manual discount, when it was made (C10). No reason code. |
| `clock_out_of_range` | `soldAt` is in the future or older than the 7-day lock (C68). No reason code. |

`StockAction`. Proposal (new question R5).

| Value | Meaning |
|---|---|
| `return_to_stock` | The goods go back on the shelf or the ingredients are reusable. The stock ledger reverses the deduction of the refunded quantity at the cost stored on the line. |
| `waste` | The goods or the made drink are lost. Stock stays deducted and the line cost is booked as waste with the reason code `refund`. |

### SaleSummary

One row of the sale list. Field names follow `SaleCreatePayload` in `sync.md`. `outletId` and `deviceId` come from the device credential of the push, not from the payload.

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Sale id, made on the device. |
| `outletId` | string, uuid | required | | Outlet of the sale. |
| `deviceId` | string, uuid | required | | Device that sold it. |
| `shiftId` | string, uuid | required | | Shift open on the device at the sale. |
| `businessDate` | string, date | required | `YYYY-MM-DD` | Server field. Business date computed at ingest from the outlet time zone and cut-off. |
| `soldAt` | string, date-time | required | with offset | Device time of the sale. Not trusted for ordering across devices. |
| `orderNumber` | string | required | 1 to 16 chars | Short daily order number, display only, not unique. |
| `receiptNumber` | string | required | 1 to 32 chars | Receipt number, unique per device. |
| `staffId` | string, uuid | required | | Staff member signed in at the sale. |
| `status` | `SaleStatus` | required | | Server field. Refund state, derived from the refunded quantities. |
| `totalAmount` | integer, int64 | required | >= 0 | Amount charged. |
| `discountAmount` | integer, int64 | required | >= 0 | Sum of discounts. |
| `taxAmount` | integer, int64 | required | >= 0 | Sum of tax. |
| `tenders` | array of `SaleTenderSummary` | required | min 1 | Tenders used. |
| `flags` | array of `SaleFlag` | required | empty when none | Server field. Problems the server accepted and flagged at ingest. |

### SaleTenderSummary

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `tenderId` | string, uuid | required | | Tender of the outlet. |
| `kind` | `TenderKind` | required | | Kind of tender at the sale. |
| `name` | string | required | | Tender name at the sale. |
| `amount` | integer, int64 | required | >= 1 | Amount applied to the sale. |

### Sale

Everything in `SaleSummary` (`flags` included), plus the fields below. The part schemas are those the cashier device pushes (see Overlaps).

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `receivedAt` | string, date-time | required | | Server field. Time the sale was ingested. |
| `orderNote` | string | nullable | max 500 chars | Order note typed by the cashier. |
| `itemsAmount` | integer, int64 | required | >= 0 | Sum of the line `lineAmount` before discounts. |
| `changeAmount` | integer, int64 | required | >= 0 | Cash change handed back. |
| `isTaxInclusive` | boolean | required | | The price mode the sale was billed with: true when item prices already contained PBJT, false when it was added on top. Copied from the sync push, also when `taxes` is empty. Decided: owner, 18 December 2026. A later change of the tenant switch never changes it. |
| `taxes` | array of `SaleTax` | required | may be empty | Tax lines of the sale. |
| `lines` | array of `SaleLine` | required | min 1 | Line snapshots. |
| `tenders` | array of `SaleTender` | required | min 1, replaces the summary type | Tenders with reference numbers. |
| `refunds` | array of `RefundSummary` | required | may be empty | Server field. Refunds of this sale, oldest first. |

### SaleTax

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `taxType` | `TaxType` | required | | Tax type. |
| `ratePercent` | string, decimal | required | percent, for example `10` | Rate used at the sale: the outlet override, or else the tenant rate. |
| `baseAmount` | integer, int64 | required | >= 0 | Amount the tax was computed on. |
| `amount` | integer, int64 | required | >= 0 | Tax amount. |

### SaleLine

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Line id, made on the device. |
| `position` | integer, int32 | required | >= 1 | Order of the line on the receipt. Added to the sync payload by the review. |
| `itemId` | string, uuid | required | | Catalogue item. The catalogue archives items and never deletes them. |
| `itemName` | string | required | | Item name at the sale. |
| `barcode` | string | nullable | | Barcode at the sale, retail items only. |
| `recipeVersionId` | string, uuid | nullable | | Recipe version used, for F&B items with a recipe. |
| `quantity` | string, decimal | required | > 0 | Quantity sold. A whole number for most items. |
| `listUnitPrice` | integer, int64 | required | >= 0 | Catalogue price of one unit at the sale. |
| `appliedUnitPrice` | integer, int64 | required | >= 0 | Unit price before discounts and modifiers. Equal to `listUnitPrice` in release 1. |
| `modifiers` | array of `SaleLineModifier` | required | may be empty | Modifier snapshots. |
| `note` | string | nullable | max 200 chars | Note on this line. |
| `taxRatePercent` | string, decimal | nullable | | Tax rate snapshot for the line. Null, and the line's tax is 0, when the item's `isTaxed` was false at the time of sale (decided 18 December 2026), so the line keeps its own answer if the flag changes later. |
| `lineAmount` | integer, int64 | required | >= 0 | (`appliedUnitPrice` plus modifier price changes) times `quantity`, before discounts. |
| `discounts` | array of `SaleLineDiscount` | required | may be empty | Discount allocation to this line. |
| `netAmount` | integer, int64 | required | >= 0 | `lineAmount` minus the discount allocations. |
| `totalAmount` | integer, int64 | required | >= 0 | Amount charged for this line: `netAmount` plus the line's share of tax when the sale's `isTaxInclusive` is false, and equal to `netAmount` when it is true. A line with `taxRatePercent` null has no tax share, so its `totalAmount` equals `netAmount` in both modes. As the device computed it. The refundable amount starts from this (C27). Added to the sync payload by the review. |
| `costAmount` | string, decimal | nullable | | Server field. Moving-average cost of the whole line, stamped when the stock ledger is written. Null when the item has no cost, when the caller lacks the cost permission `costs.view` (C3, name is a proposal, roles PRD LUM-A-32), and for a device caller. A decimal string (team item 18). |
| `refundedQuantity` | string, decimal | required | >= 0 | Server field. Quantity refunded so far. |
| `refundedAmount` | integer, int64 | required | >= 0 | Server field. Amount refunded so far. |

### SaleLineModifier

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `modifierId` | string, uuid | required | | Catalogue modifier. The catalogue archives and never deletes. |
| `modifierGroupId` | string, uuid | required | | Group of the modifier. |
| `name` | string | required | | Modifier name at the sale, for example `Extra shot`. |
| `priceDelta` | integer, int64 | required | may be negative | Price change per unit of the line. |
| `ingredientDeltas` | array of `IngredientQuantity` | required | 0 to 20 items | Copy of the ingredient deltas of the option, as the device held them at the sale. A negative `quantity` removes an ingredient. Empty means no stock effect. Stock reads these, never the current catalogue. Proposal (C62). |

Whether a drink size is a modifier is open (O4).

### SaleLineDiscount

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `applicationId` | string, uuid | required | | Shared by every line that carries a share of one order discount. |
| `discountId` | string, uuid | nullable | | Preset discount. Null for a manual discount. |
| `origin` | `DiscountOrigin` | required | | How the discount was applied. |
| `name` | string | required | | Discount name at the sale. |
| `kind` | `DiscountKind` | required | | Percent or fixed amount. |
| `scope` | `DiscountScope` | required | | Line or order. |
| `percent` | string, decimal | nullable | | Percent when `kind` is `percent`. |
| `amount` | integer, int64 | required | >= 0 | Amount allocated to this line. |
| `reason` | string | nullable | max 200 chars | Reason typed or set on the preset. |
| `beneficiaryStaffId` | string, uuid | nullable | | Staff member who got the discount, for an employee discount (O6). |

### SaleTender

Everything in `SaleTenderSummary`, plus:

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Tender row id, made on the device. |
| `tenderedAmount` | integer, int64 | nullable | >= `amount` | Cash handed over. Null for non-cash. |
| `referenceNumber` | string | nullable | max 64 chars | Reference the cashier typed, for matching at till close. |

### RefundSummary

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Refund id. |
| `saleId` | string, uuid | required | | Sale refunded. |
| `outletId` | string, uuid | required | | Outlet of the sale. |
| `businessDate` | string, date | required | | Business date of the refund, not of the sale. |
| `createdAt` | string, date-time | required | with offset | Server time of the refund. |
| `reason` | `RefundReason` | required | | Reason. |
| `kind` | `TenderKind` | required | | Kind of tender paid back. |
| `totalAmount` | integer, int64 | required | > 0 | Amount paid back. |
| `taxAmount` | integer, int64 | required | >= 0 | PBJT inside `totalAmount`. The server takes it from the tax of the refunded lines in the same proportion as their amounts (C97). |
| `staffId` | string, uuid | required | | Staff member who refunded. |

### Refund

Everything in `RefundSummary` (`taxAmount` included), plus:

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `shiftId` | string, uuid | nullable | | Shift whose cash or totals the refund moved. Null for a non-cash refund without a shift. |
| `deviceId` | string, uuid | nullable | | Cashier device that made the refund. Null when the back office did. |
| `staffName` | string | required | | Name of the staff member at the refund. |
| `note` | string | nullable | max 500 chars | Free text. Required when `reason` is `other`. |
| `tenderId` | string, uuid | required | | Tender record paid back. |
| `tenderName` | string | required | | Tender name now. |
| `referenceNumber` | string | nullable | max 64 chars | Reference of the pay-back, for matching. |
| `lines` | array of `RefundLine` | required | min 1 | Refunded lines. |

### RefundLine

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `saleLineId` | string, uuid | required | | Line of the sale. |
| `itemName` | string | required | | Item name copied from the sale line. |
| `quantity` | string, decimal | required | > 0 | Quantity refunded. |
| `amount` | integer, int64 | required | > 0 | Amount refunded for this quantity. |
| `stockAction` | `StockAction` | required | | Stock effect. |
| `costAmount` | string, decimal | nullable | | Cost of the refunded quantity, taken from the sale line. Null when the line cost is null, as `SaleLine.costAmount`. |

### RefundCreate

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Refund id made by the client. It is the idempotency key. |
| `staffId` | string, uuid | nullable | | Staff member signed in on the device who refunds. Required from a device caller. From the back office it must be null, and the signed-in account is the staff member. Proposal (R10). |
| `reason` | `RefundReason` | required | | Reason. |
| `note` | string | nullable | max 500 chars | Required when `reason` is `other`. |
| `lines` | array of `RefundLineCreate` | required | min 1, no sale line twice | Lines to refund. |
| `tenderId` | string, uuid | required | enabled at the sale's outlet | Tender to pay back. |
| `referenceNumber` | string | nullable | max 64 chars | Reference of the pay-back. |
| `shiftId` | string, uuid | nullable | required when the tender is `cash` | Open shift that carries the cash movement. Proposal (C17): from a device it must be an open shift on that device. From the back office the shift is open at the sale's outlet. |

### RefundLineCreate

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `saleLineId` | string, uuid | required | | Line to refund. |
| `quantity` | string, decimal | required | > 0, at most what remains | Quantity to refund. |
| `stockAction` | `StockAction` | required | | Stock effect of this line. |

The client sends quantities, never amounts. The server computes each line amount: the line `totalAmount` times the refunded quantity over the sold quantity, rounded to whole rupiah, and the last remaining quantity takes the rest, so the lines of all refunds never add up to more than the line `totalAmount`. The line `totalAmount` is stored on the sale with the price mode it was billed with (`Sale.isTaxInclusive`), so a refund never reads the current tenant switch. The refund `taxAmount` is the tax inside the refunded line amounts, in the same proportion. The rounding rule is half up (team item 18).

### PageMeta

Content of `meta` on a cursor list response. Field names are a team point inside item 20; this draft uses the names of the review.

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `hasMore` | boolean | required | | True when `nextCursor` leads to more rows. |
| `nextCursor` | string | nullable | opaque | Cursor for the next page. Null on the last page. |

## Operations

Common to all operations: envelope on every 2xx (`result` holds the data), `ErrorBody` on every error, and `x-request-id` header and parameter. 401 (no or expired credential) and 403 (role lacks the permission, outlet outside the caller's scope, revoked device credential) use the auth codes of block 11 or 17, which the auth and devices areas define. A revoked device credential is accepted by `pushOperations` only (`sync.md`). 500 uses `E-100001` and 503 uses `E-100004`. 429 uses a shared block 10 code, not assigned yet. Validation failures answer 400 and state conflicts 409 (team point, LUM-A-29). Reads never write.

### listSales

- Method and path: `GET /api/sales`
- Tag: `sales`
- Caller: web back office, owner app. The cashier device while online, to find a sale to refund (proposal, R11).
- Auth and permission: back-office session or owner app bearer token. Permission `sales.view` (proposal name, O1). Rows are limited to the outlets in the caller's membership scope. A device credential gets no role permission and reads only the sales of its own outlet (R11). A revoked device gets 403.
- Request: query parameters, all optional.
  - `outletId` uuid. An outlet outside the caller's scope gives 403.
  - `businessDateFrom`, `businessDateTo` date, both inclusive.
  - `shiftId` uuid, `staffId` uuid, `deviceId` uuid.
  - `tenderId` uuid, `tenderKind` `TenderKind`. A sale matches when any of its tenders matches.
  - `orderNumber` string. Exact match, ignoring case. Not unique, so use it with `outletId` and a business date.
  - `receiptNumber` string. Exact match. Unique per device only, so several sales can match.
  - `status` `SaleStatus`.
  - `sort` enum `soldAt` or `-soldAt`, default `-soldAt`. Ties break by `id`.
  - `limit` integer 1 to 200, default 50. `cursor` opaque string from `meta.nextCursor`.
- Response: 200, `result` is an array of `SaleSummary`, `meta` is `PageMeta`. No total (team item 20).
- Errors:
  - 400 shared block 10 code, not assigned yet: `cursor` is malformed or was made with other filters or sort.
  - 400 shared block 10 code, not assigned yet: a filter value is invalid, for example `businessDateFrom` after `businessDateTo`. `field` names the parameter.
  - 401, 403: block 11.
- Rules:
  - Business dates are the stored `businessDate`, never converted by the client (team item 21).
  - A sale appears after its push is acknowledged, flagged or not. A quarantined op holds no sale and is not listed (see Overlaps).
  - Allowed in every subscription state. A read-only tenant keeps reports and export (CLAUDE.md, Fixed).
  - The database needs an index per filter used with `outletId`. A list with no outlet and no date range is allowed and is bounded by `limit`.
- Status: Working default for paging and dates (team items 20, 21). The filter set is a Proposal (O1).

### getSale

- Method and path: `GET /api/sales/{saleId}`
- Tag: `sales`
- Caller: web back office, owner app, cashier device while online (R11).
- Auth and permission: as `listSales`.
- Request: path parameter `saleId`, uuid.
- Response: 200, `result` is `Sale`.
- Errors:
  - 404 `E-400001`: no such sale for this tenant, or the sale is in an outlet outside the caller's scope. The two cases look the same.
  - 401, 403: block 11.
- Rules: returns the snapshots as pushed. A later catalogue, price, staff or tender rename never changes it. `lines[].refundedQuantity` and `refundedAmount` and `refunds` show the refund state. Allowed in a read-only tenant. `costAmount` is null without the cost permission `costs.view` and for a device caller (R9).
- Status: Proposal (O1, O4, O6). Money and decimal formats follow team item 18.

### createRefund

- Method and path: `POST /api/sales/{saleId}/refunds`
- Tag: `refunds`
- Caller: web back office, and the cashier device while online (owner decision of 18 December 2026).
- Auth and permission: back-office session with the CSRF header (team item 23), or a device credential bound to an enrolled, not revoked device. Permission `sales.refund` (proposal name, O1: a named exception to `view` and `manage`) held by the role of the staff member who refunds: the signed-in account for the back office, `staffId` for a device (R10). The Cashier template does not have to include it. No supervisor approval step exists (17 December 2026): a caller without the permission gets 403.
- Request: path parameter `saleId`. Body `RefundCreate`.
- Response: 201, `result` is `Refund`. A replay of the same `id` with the same body returns 200 and the same `Refund`.
- Errors:
  - 404 `E-400001`: sale not found or outside scope. For a device, a sale of another outlet is outside scope, and so is a sale that no device has pushed yet.
  - 400 `E-400003`: a `saleLineId` is not a line of this sale, or a line is listed twice. `field` is `lines.<n>.saleLineId`.
  - 400 `E-400005`: `tenderId` is unknown or not enabled at the sale's outlet.
  - 400 `E-400006`: the tender is cash and `shiftId` is missing.
  - 400 `E-400008`: `reason` is `other` and `note` is empty.
  - 409 `E-400004`: a quantity is above what remains refundable on its line. `field` is `lines.<n>.quantity`.
  - 409 `E-400007`: `shiftId` is not an open shift at the sale's outlet, or, for a device caller, not an open shift on that device.
  - 409 shared block 10 code, not assigned yet: `id` was used before with a different body.
  - 403 shared block 10 code, not assigned yet: the tenant is read-only. Whether a read-only tenant may refund waits on the billing question (R6).
  - 400 shared block 10 code, not assigned yet: a device caller sent no `staffId`, or a back-office caller sent one (R10).
  - 403, block 11 or 17 code: the device credential is revoked.
  - 401, 403: block 11. 403 also when the role of the staff member lacks `sales.refund`, or the staff member is not active in the sale's outlet.
- Rules:
  - One transaction: lock the sale row, check refundable quantities, compute amounts, write the refund and its lines, write the audit event, write the stock ledger rows, write the cash movement. Any failure writes nothing.
  - Online-only (Q13): there is no op for it in the sync push, so a device cannot queue a refund offline. A device must push its outbox before it calls, so the sale and its shift are on the server. How the device finds the sale is R11.
  - A refund made on a device takes its cash from the open shift of that device. The device writes no refund of its own: the server writes the cash movement, and the device learns it at its next pull (sync N13).
  - Idempotent by `id`. A retry after a lost response is safe.
  - Partial and full: a refund may name any quantity of any lines, as often as needed, until every quantity is refunded. A full refund lists every line with its whole remaining quantity. Sale `status` moves to `partially_refunded` or `refunded`. No time limit after the sale.
  - Amount: computed by the server as described under `RefundLineCreate`.
  - Refund tender: one tender per refund. Proposal: it need not be the tender of the sale (R2).
  - Cash: a cash refund needs an open shift and writes a cash-out movement of `totalAmount` in that shift, so expected cash falls. Proposal (C17): from a device the shift is that device's open shift. From the back office the shift is an open shift at the sale's outlet named by the manager. Which shift the cash leaves waits on the shifts question C17. A non-cash refund writes no cash movement. If `shiftId` is given for a non-cash refund, the refund counts in that shift's tender totals.
  - Business date (R7, owner question shared with reports): the refund gets its own business date from the outlet time zone and cut-off at the time of the refund. Sales reports count it on that date, and the sale's own day is not changed. A refund that carries a `shiftId` counts in the day-close totals of the business date of that shift (shifts area, C16).
  - Stock: per line, `return_to_stock` reverses the deduction for the refunded quantity at the cost stored on the line, and `waste` keeps the deduction and books the cost as waste. Modifier ingredients follow the line.
  - Tenders with a reference number appear in the day-close list so the owner can match them by hand (team item 26).
  - A refund cannot be edited or deleted. A wrong refund is fixed by the owner outside the API until a later release.
  - Read-only tenant: the refund writes money and stock. Whether it is blocked waits on the billing question (R6).
- Status: Decided for the callers: the back office and the cashier app while online, by a staff member whose role has the refund permission (owner decision of 18 December 2026, C25). The online-only part is Decided (Q13, 10 December 2026). Proposal (C17) for the shift a cash refund leaves, which for a device is its open shift. Proposal for the rest. Waits on R2 to R6, R10, R11 and C17.

### listRefunds

- Method and path: `GET /api/refunds`
- Tag: `refunds`
- Caller: web back office, owner app.
- Auth and permission: as `listSales`. Permission `sales.view`.
- Request: query parameters, all optional: `outletId`, `saleId`, `shiftId`, `staffId`, `tenderKind` (`TenderKind`), `reason`, `businessDateFrom`, `businessDateTo` (the refund's business date), `sort` (`createdAt` or `-createdAt`, default `-createdAt`), `limit` (1 to 200, default 50), `cursor`.
- Response: 200, `result` is an array of `RefundSummary`, `meta` is `PageMeta`. No total.
- Errors: 400 shared block 10 codes for a bad cursor or filter, as `listSales`. 401, 403: block 11.
- Rules: same scope and read-only rules as `listSales`.
- Status: Proposal (O1). Cursor paging is the working default of team item 20.

### getRefund

- Method and path: `GET /api/refunds/{refundId}`
- Tag: `refunds`
- Caller: web back office, owner app.
- Auth and permission: as `listSales`.
- Request: path parameter `refundId`, uuid.
- Response: 200, `result` is `Refund`.
- Errors: 404 `E-400002` when the refund does not exist or is outside the caller's scope. 401, 403: block 11.
- Rules: allowed in a read-only tenant.
- Status: Proposal (O1).

### Error codes of block 40

| Code | Status | Meaning |
|---|---|---|
| `E-400001` | 404 | Sale not found. |
| `E-400002` | 404 | Refund not found. |
| `E-400003` | 400 | A refund line names a sale line that is not on the sale, or twice. |
| `E-400004` | 409 | Refund quantity is above what remains refundable. |
| `E-400005` | 400 | Tender unknown or not enabled at the outlet. |
| `E-400006` | 400 | A cash refund has no `shiftId`. |
| `E-400007` | 409 | The shift is not open at the sale's outlet. |
| `E-400008` | 400 | `note` is required when the reason is `other`. |
| `E-400009` | flag | Proposal. Flag reason `unknown_reference`: a line names an item that is not in the tenant. |
| `E-400010` | flag | Proposal. Flag reason `unknown_reference`: a payment names a tender that is not in the tenant. |
| `E-400011` | flag | Proposal. Flag reason `unknown_reference`: the sale names a staff member that is not in the tenant. |
| `E-400012` | flag | Proposal. Flag reason `receipt_number_reused`: the receipt number is already used on this device by another sale. |
| `E-400013` | flag | Proposal. Flag reason `totals_mismatch`: the totals do not add up. Whether ingest checks them is sync N1. |

The last five codes have no HTTP status and refuse nothing. Each is the reason behind a `SaleFlag` of a sale that ingest accepted. `pushOperations` reports it as the `code` of a `SyncOperationError` in an `applied` result (`sync.md`). An unknown shift uses `E-150010` of the shifts area and the same flag `unknown_reference`. The flags `staff_lacked_permission` and `clock_out_of_range` have no code.

## Open questions

| Id | Question | Who decides | Operations that wait |
|---|---|---|---|
| O1 | Review of the first slice: filter set, permission names (`sales.view`, `sales.refund`), which role templates hold them, whether there is a void permission (LUM-A-32), and the exact sale fields. | Owner | all five |
| R2 (new) | Must the refund tender equal the tender of the sale? This draft allows any enabled tender. | Owner | createRefund |
| R3 (new) | Are partial refunds by quantity in release 1, and how is the amount of a partial refund computed? This draft says yes, prorated from `SaleLine.totalAmount`, tax included (C27, C97). Waits on Q21. | Owner for scope, team for rounding | createRefund |
| R4 (new) | The list of refund reasons: fixed enum or configurable per tenant (Lightspeed has custom reasons). | Team | createRefund, listRefunds |
| R5 (new) | Stock effect of a refund: the owner chose deduction at payment (Q20), but no decision says whether a refund returns stock or books waste. This draft lets the staff member choose per line. | Owner | createRefund |
| R6 | Writes by a read-only tenant, refunds included: one owner question, owned by the billing area (its N5). | Owner | createRefund |
| R7 | Which business date a refund counts on: one owner question shared with the reports area (C2). This draft proposes the refund's own date in sales reports. The day-close report counts a refund with a `shiftId` in the date of its shift (C16). | Owner | createRefund, shift and day-close reports |
| R8 (new) | Does a refund slip carry a printed refund number? None is designed. | Team | createRefund |
| R10 (new) | How does the server know which staff member refunds on a device, when the device credential names only the device and the PIN is checked on the device? Proposal: the body carries `staffId`, and the server checks that the staff member is active in the sale's outlet and that the role holds `sales.refund`, as it does for a pushed op (sync C10). No PIN travels. | Team | createRefund |
| R11 (new) | How does the cashier find the sale to refund, when sales are not pulled to devices? Proposal: `listSales` and `getSale` also accept a device credential, limited to the device's outlet. | Team | listSales, getSale |
| R9 (new) | Who may see cost on a sale line (`costAmount`)? Proposal: holders of the one cost permission `costs.view` (C3), and never a device caller. | Owner to confirm | getSale, createRefund |
| O4 | Drink size as modifier or separate item. | Owner | getSale (modifiers) |
| O6 | Employee discount rules and the beneficiary field. | Owner | getSale (discounts) |
| O7 | Open shift when selling is blocked. | Owner | createRefund (cash refund in a shift) |
| C17 | Which shift the cash of a refund leaves from: one owner question shared with the shifts area. Proposal (C17): a cash refund on a device leaves the device's open shift. For a back-office refund the manager names an open shift of the sale's outlet, and with none open a cash refund from the back office is refused. | Owner | createRefund |
| Selling settings N11 | How PBJT is split out of an inclusive price and across lines. The switch itself is decided (18 December 2026). Owned by the selling settings area. | Owner to confirm | getSale (`SaleTax.baseAmount`, line `totalAmount`) |
| Void | Whether a void after payment is a refund with a reason (Scope). Part of O1. | Owner | createRefund |
| Q21 | The bill calculation order, and whether release 1 has cash rounding (the draft says no), so the meaning of `totalAmount` and `taxAmount` is fixed. | Owner | getSale, createRefund |
| 18 | Money on the wire: the rounding rule for percent amounts. | Team | getSale, createRefund |
| 20 | Paging field names in `meta`. This draft uses `nextCursor` and `hasMore`, and `limit` and `cursor` as parameters. | Team | listSales, listRefunds |
| 22, 23 | API prefix and session, CSRF header for unsafe methods. | Team and owner | createRefund |
| LUM-A-29 | Validation status 400 for a bad body or parameter, 409 for state conflicts. | Team | all five |

Blocking most operations: O1, R3.

## Overlaps

- Sale snapshot schemas: `SaleLine`, `SaleLineModifier`, `SaleLineDiscount`, `SaleTender`, `SaleTax` and the ids `Sale.id`, `SaleLine.id`, `SaleTender.id`. Sync wins on field names, because it is the contract the device writes. This area adds only server fields (`receivedAt`, `businessDate`, `status`, `flags`, `refunds`, `refundedQuantity`, `refundedAmount`, `costAmount`). The review adds `position` and a per-line `totalAmount` to the sync payload, and the sync area must carry them under these names. `outletId` and `deviceId` come from the device credential. The arithmetic of the totals, whether prices include tax, and the maxima of `orderNumber`, `receiptNumber`, `referenceNumber` and `orderNote` are agreed with the sync area.
- `TenderKind`, the `Tender` resource, `tenderId` and the outlet tender list: the selling settings and outlets areas. `createRefund` checks `tenderId` against it.
- `PageMeta` and the `limit` and `cursor` rules: shared by every cursor list. The orchestrator should define one schema.
- `businessDate`: computed at ingest by the sync area. Refund business date uses the same outlet cut-off function.
- Cash movements, shift totals and the check that a shift is open: the shifts and till close area. `createRefund` writes a `cash_refund` movement, the `CashMovementKind` value of the shifts area, and the shift totals must subtract refunds by tender.
- Day-close report: the shifts area counts a refund that carries a `shiftId` as a negative amount per tender in the business date of its shift (C16), with reference numbers. Sales reports use the refund's own business date.
- Stock ledger: the stock area must define the reversal and waste entry types and the waste reason code `refund`.
- Permission strings (`<area>.<action>`), role templates and outlet scope: the roles area. Staff and device credentials: the identity and device areas. A device refund checks the staff member from `staffId` (R10).
- Sync: a refund is an online HTTP call, never an op in the log. The device pushes first, and learns the cash movement of its own shift by pull (sync N13).
- Export of sales and refunds: the reports area. This draft has only list and detail reads.
- Quarantined ops from sync hold no sale. `listSales` does not show them, and the sync area decides how they are shown. A flagged sale is listed with its `flags`.
- Audit event for a refund: the audit area, if any.
