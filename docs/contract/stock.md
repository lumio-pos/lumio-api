# Stock records contract draft

Draft for owner review. No code. Paths use the working default of team item 22 (`/api`, the owner still confirms it with `lumio-web` O3). Every 2xx body is the envelope with the data in `result`. Every error is `ErrorBody`. Every operation also takes the `x-request-id` parameter and returns the `x-request-id` header, as `.claude/rules/openapi.md` requires, and is not repeated below.

Conventions used in every operation:

- Auth errors come from the auth block (11) and are named here only by status: 401 no valid credential, 403 the role lacks the permission or the outlet is outside the caller's scope. Their codes are assigned by the identity area.
- 500 `E-100001` and 503 `E-100004` are the shared block 10 codes. They are not repeated per operation.
- Shared block 10 codes, not assigned yet: invalid query or parameter, invalid cursor, client id reused with another body, tenant read-only. A bad body uses `E-100005`.
- Validation errors use status 400 and state conflicts use 409. This is a team point (LUM-A-29 uses 400).
- Writes by a read-only tenant are one owner question owned by the billing area. Each write operation below shows the refusal only as "tenant read-only (shared block 10 code, not assigned yet), if the owner refuses stock writes".
- Quantities are decimal strings with up to 3 decimals (team item 18, option C). Unit costs and cost values are rupiah as decimal strings with up to 4 decimals, because a moving-average cost has fractions (team item 18). The rounding rule for fractions is still open there.
- Permission strings below are proposals in the form `<area>.<action>`, with the `view` and `manage` pattern of C50: `stock.view` and `stock.manage`, plus `costs.view` for the cost fields (C3). The names wait on O1 and on the roles PRD (LUM-A-32). A cost field is null when the caller lacks `costs.view`: `averageCostAmount`, `unitCostAmount`, `totalCostAmount`, `averageCostAfterAmount`, `differenceCostAmount` and `totalDifferenceCostAmount`.
- A request body that creates stock data carries a client-made `id` (UUID), as drafted. Whether every create takes one is catalogue N11, a single team point for catalogue, stock and selling settings, and this draft does not decide it. As drafted, a repeat of the same `id` with the same content returns the stored result with status 200 and changes nothing. A repeat with other content is 409, shared block 10 code, not assigned yet. This keeps a retried request from counting twice, and the same bodies can later travel as sync ops.

## Scope

- Stock is kept per outlet and per item, with an on-hand quantity, a moving-average cost and an optional low-stock threshold. Basis: owner decision Q20 (10 December 2026) and the release 1 scope (11 December 2026). The field set is a proposal (O1).
- One append-only stock ledger holds every change. Movement types: `sale`, `refund_return`, `goods_in`, `adjustment`, `waste`, `count`. Stock can be kept for an item or for an ingredient. One `itemId` field names either. What an ingredient is waits on catalogue N6. A row is never edited or deleted. Basis: Q20 and `client-needs.md`, "Stock ledger". The type list is a proposal (O1).
- Moving-average cost: a goods receipt and a refund return recompute the average, other movements use it and never change it. Basis: Q20 (moving-average cost) and C61. The formulas are a proposal (O1).
- Goods in, manual adjustments, the waste log with reasons and the stock count are written in the back office. Basis: stock records are in release 1 (11 December 2026). The operations are a proposal (O1). Which of them a cashier device may also do offline is open (new question N1).
- Stock is deducted at payment, through the recipe version when the item has a recipe. Negative stock is allowed and flagged, never refused. Basis: Q20 and release 1 recipes mixed per order (11 December 2026). The server effect is described below and has no HTTP operation of its own.
- Low-stock thresholds per outlet and item, a list of low and negative items for the owner, and one push event when an item falls to its threshold. Basis: `client-needs.md`, "Push alerts to the owner app", and team item 24. Thresholds are a proposal (O1).
- A lapsed (read-only) tenant keeps reading stock and its ledger. Basis: Q4b and `client-needs.md` (reports and export stay available). Whether its stock writes are refused waits on the billing question about writes by a read-only tenant. A sale already made on a device and pushed later is still applied and still deducts stock, because sync never drops a sale (what else a blocked device may push is O7).

## Sale deduction at payment (server effect, no operation)

Sync push and the sales area own the request. This is what the server does to stock when it applies a paid sale.

1. For each sale line the server writes movements in the same transaction as the sale. A line with a recipe version deducts its ingredients, whether or not the item itself is stocked. A line with no recipe version deducts the item itself when the item's `isStocked` is true. A line with neither writes none.
2. An item without a recipe writes one `sale` movement of `-quantity`. An item with a recipe writes one `sale` movement per ingredient. The quantity is the ingredient quantity of the recipe version stored on the line, times the line quantity, plus or minus the ingredient effect of its modifiers. The movement stores the sale id, the sale line id and the recipe version id. The modifier ingredient deltas are read from the `ingredientDeltas` of the sale line modifiers, so a sale that syncs late never uses changed deltas (C62, new question N14).
3. The movement uses the stock level's average cost at the moment it is applied, and stores it as `unitCostAmount`. The line cost on the sale snapshot is the sum of these costs (assessment, new question N5).
4. If on-hand ends below zero, the movement is written anyway, `isNegativeAfter` is true and the level reads `isNegative` true. Nothing is refused and the sale is never rejected for stock.
5. The pair (sale line id, item or ingredient id) is unique, so a sale pushed twice deducts once.
6. A missing stock level row is created at zero on first use.
7. `occurredAt` and `businessDate` of the movement are those of the sale. The average used is the one at apply time, so a sale that syncs late uses the average of the day it syncs.
8. A refund (online, refunds area) carries a `stockAction` per refund line, and the sales-refunds draft owns that field. For `return_to_stock` the server writes a `refund_return` movement for the refunded quantity, at the cost stored on the sale line (new question N12), and recomputes the average as `goods_in` does (C61), so on-hand times average still equals the ledger sum. For `waste` stock stays deducted and the cost is booked as waste with reason `refund`. The draft writes a `refund_return` movement and a `waste` movement of the same quantity and cost, so on-hand does not change and the waste cost shows in waste totals (new question N13). The pair nets to zero quantity and zero value, so the average after it is the average before it. For a recipe line both are written per ingredient.

Overlap with sync: the op types that carry a sale are in the sync area. Only this deduction effect and its idempotency key are described here. Stock deltas that sync carries come from the sale and refund, never from a stock operation of the device.

## Resources

### StockLevel

Stock of one item in one outlet. A row exists once the item has had a movement or a threshold.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | | Outlet of the stock. |
| `itemId` | string, uuid | required | | Id of the stocked catalogue item or ingredient. One field names either, until catalogue N6 says what an ingredient is (stock N2). |
| `itemName` | string | required | | Name from the catalogue now, not a snapshot. |
| `unit` | string | required | | Base unit label from the catalogue, such as `pcs`, `g`, `ml`. |
| `onHand` | string, decimal | required | pattern `^-?\d+(\.\d{1,3})?$` | Quantity on hand in the base unit. Negative is allowed. |
| `averageCostAmount` | string, decimal | nullable | pattern `^\d+(\.\d{1,4})?$` | Moving-average cost per base unit, rupiah. `"0"` before the first receipt (new question N4). Null when the caller lacks `costs.view`. |
| `lowStockThreshold` | string, decimal | nullable | pattern `^\d+(\.\d{1,3})?$` | Alert level. Null means no alert level. |
| `isLow` | boolean | required | | True when a threshold is set and `onHand` is at or below it. Includes negative. |
| `isNegative` | boolean | required | | True when `onHand` is below zero. |
| `updatedAt` | string, date-time | required | RFC 3339 with offset | Time of the last movement or threshold change. |

### StockMovementType (enum)

- `sale`: a paid sale took stock out. Negative delta.
- `refund_return`: a refund put stock back. Positive delta. Recomputes the average cost as `goods_in` does (C61). Also written before the matching `waste` row when a refund has `stockAction` `waste`.
- `goods_in`: goods received. Positive delta. Recomputes the average cost.
- `adjustment`: a manual correction. Positive or negative delta.
- `waste`: stock lost. Negative delta. Always has a reason. A refund with `stockAction` `waste` writes it with reason `refund`.
- `count`: the difference found by a stock count. Positive or negative delta.

### StockReason (enum)

Used on `waste` and `adjustment` movements. A reason that does not fit the type is rejected (`E-220005`). The values `refund` and the movement types are owned here, the refund's `stockAction` is owned by the sales-refunds area. A proposal (O1, `staff_meal` also O6, list shape new question N3).

- `expired`: waste. Past its date.
- `spoiled`: waste. Went bad before its date.
- `damaged`: waste. Broken or damaged in handling.
- `mistake`: waste. Made wrong or dropped.
- `staff_meal`: waste. Given to staff (O6 recommendation).
- `opening_balance`: adjustment. First stock entered for an item.
- `correction`: adjustment. A fix to a wrong figure.
- `refund`: waste. Written only by the server for a refunded line with `stockAction` `waste`. A client request that sends it is rejected (`E-220005`).
- `other`: waste or adjustment. Needs a `note`.

### StockMovement

One row of the ledger.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Movement id. For `sale` it is made by the server. For the others it is the client-made `id`. |
| `outletId` | string, uuid | required | | Outlet. |
| `itemId` | string, uuid | required | | Item or ingredient. |
| `itemName` | string | required | | Name from the catalogue now. |
| `type` | StockMovementType | required | | Why stock moved. |
| `quantityDelta` | string, decimal | required | non-zero, pattern `^-?\d+(\.\d{1,3})?$` | Signed change in the base unit. |
| `unitCostAmount` | string, decimal | nullable | pattern `^\d+(\.\d{1,4})?$` | Cost per base unit used for this movement, rupiah. For `goods_in` it is the price paid. For `refund_return` it is the cost stored on the sale line. For others it is the average at apply time. Null when the caller lacks `costs.view`. |
| `totalCostAmount` | string, decimal | nullable | | `quantityDelta` times `unitCostAmount`, rupiah, signed. A loss reads negative. Null when the caller lacks `costs.view`. |
| `averageCostAfterAmount` | string, decimal | nullable | | Average cost of the level after this movement. Null when the caller lacks `costs.view`. |
| `isNegativeAfter` | boolean | required | | True when on-hand was below zero after this movement was applied. |
| `reason` | StockReason | nullable | | Set for `waste` and `adjustment`. Null for other types. `refund` only on a `waste` row written for a refund. |
| `note` | string | nullable | max 500 | Free text. Required when `reason` is `other`. |
| `reference` | string | nullable | max 100 | Supplier invoice number on `goods_in`. |
| `documentId` | string, uuid | nullable | | Id of the receipt or the stock count that wrote it. |
| `saleId` | string, uuid | nullable | | Set on `sale`, `refund_return` and the `waste` row of a refund. |
| `saleLineId` | string, uuid | nullable | | Set on `sale`, `refund_return` and the `waste` row of a refund. |
| `recipeVersionId` | string, uuid | nullable | | Recipe version used, when the line had a recipe. |
| `staffId` | string, uuid | nullable | | Staff member who did it. Null for a system write. |
| `refundId` | string, uuid | nullable | | Refund that wrote the row, when one did. |
| `occurredAt` | string, date-time | required | RFC 3339 with offset | When it happened. Server time for back-office writes, the sale time for sales. |
| `businessDate` | string, date | required | `YYYY-MM-DD` | Business day of the outlet for `occurredAt` (team item 21). |
| `createdAt` | string, date-time | required | | When the server wrote the row. |

### StockReceiptCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made receipt id, for idempotency. |
| `reference` | string | nullable | max 100 | Supplier invoice or delivery note number. |
| `note` | string | nullable | max 500 | Free text. |
| `lines` | array of StockReceiptLineCreate | required | 1 to 200 items, one line per item | Goods received. |

### StockReceiptLineCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | stocked item or ingredient | Item received. |
| `quantity` | string, decimal | required | greater than 0, up to 3 decimals | Received quantity in the base unit. |
| `unitCostAmount` | string, decimal | required | 0 or more, up to 4 decimals | Price paid per base unit, rupiah. |

### StockAdjustmentCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made id. It becomes the movement id. |
| `itemId` | string, uuid | required | stocked item or ingredient | Item to correct. |
| `quantityDelta` | string, decimal | required | non-zero, up to 3 decimals | Signed change. |
| `reason` | StockReason | required | `opening_balance`, `correction` or `other` | Why. |
| `note` | string | nullable | max 500 | Required for `other`. |

### WasteEntryCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made id. It becomes the movement id. |
| `itemId` | string, uuid | required | stocked item or ingredient | Item lost. |
| `quantity` | string, decimal | required | greater than 0, up to 3 decimals | Quantity lost, positive. Stored as a negative delta. |
| `reason` | StockReason | required | `expired`, `spoiled`, `damaged`, `mistake`, `staff_meal` or `other`. `refund` is not accepted. | Why. |
| `note` | string | nullable | max 500 | Required for `other`. |

### StockCountCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made count id. |
| `name` | string | nullable | max 100 | Label, such as `Weekly count`. |
| `lines` | array of StockCountLineCreate | required | 1 to 500 items, one line per item | Counted items. Items not listed are not counted and not changed (a partial count). |

### StockCountLineCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | stocked item or ingredient | Item counted. |
| `countedQuantity` | string, decimal | required | 0 or more, up to 3 decimals | Quantity found on the shelf. |

### StockCount

A stored count. It is final once created.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Count id. |
| `outletId` | string, uuid | required | | Outlet. |
| `name` | string | nullable | | Label. |
| `countedBy` | string, uuid | required | | Staff member who counted. |
| `countedAt` | string, date-time | required | | When the server applied it. |
| `businessDate` | string, date | required | | Business day of `countedAt`. |
| `totalDifferenceCostAmount` | string, decimal | nullable | | Sum of `differenceCostAmount` of the lines, rupiah, signed. Null when the caller lacks `costs.view`. |
| `pendingDeviceCount` | integer, int32 | required | min 0 | Devices of the outlet that had unsynced ops when the count was applied, from the `pendingOperationCount` of their last push (sync area). A sale made on such a device before the count and synced after it is deducted after the count, so the count may be off by it. The back office can warn. Proposal. |
| `lines` | array of StockCountLine | required | | Result per item. Empty in the list operation, full in the get and create operations. |

### StockCountLine

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | | Item. |
| `itemName` | string | required | | Name when counted. |
| `expectedQuantity` | string, decimal | required | | On-hand at the moment the count was applied. |
| `countedQuantity` | string, decimal | required | | Quantity entered. |
| `difference` | string, decimal | required | | `countedQuantity` minus `expectedQuantity`. Fixed at apply time. A sale that syncs later does not change it. |
| `differenceCostAmount` | string, decimal | nullable | | `difference` times the average cost then, rupiah, signed. Null when the caller lacks `costs.view`. |
| `movementId` | string, uuid | nullable | | The `count` movement. Null when `difference` is zero (no movement is written). |

### LowStockThresholdUpdate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `lowStockThreshold` | string, decimal | nullable | 0 or more, up to 3 decimals | New alert level. Null removes it. |

### StockAlert

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | | Outlet. |
| `outletName` | string | required | | Outlet name now. |
| `level` | StockLevel | required | | The stock level that is low or negative. |

Paging facts in `meta` follow team item 20. Its field names are still open there. This draft uses, for offset lists, `meta.page`, `meta.pageSize`, `meta.total`, and for cursor lists, `meta.nextCursor` (null on the last page) and `meta.hasMore`.

## Operations

### listStockLevels

- Method and path: `GET /api/outlets/{outletId}/stock-levels`
- Tag: stock
- Caller: web back office, owner app
- Auth and permission: session cookie (web) or bearer token (owner app). `stock.view`, and the outlet in the caller's scope.
- Request: path `outletId` (uuid). Query `search` (text in the item name), `status` (`all` default, `low`, `negative`), `page` (default 1), `pageSize` (default 50, max 200), `sort` (`itemName` default, `-itemName`, `onHand`, `-onHand`).
- Response: 200, `result` is an array of `StockLevel`. Offset paging with a total (the list is bounded by the catalogue, team item 20).
- Errors: 401, 403, 404 outlet not found (outlets area code), 400 invalid query or parameter (shared block 10 code, not assigned yet).
- Rules: lists items that have a stock level row, including items with a threshold only. `status=low` includes negative items. Allowed for a lapsed tenant.
- Status: Proposal (O1). Wire format follows team items 18, 20 and 22.

### getStockLevel

- Method and path: `GET /api/outlets/{outletId}/stock-levels/{itemId}`
- Tag: stock
- Caller: web back office, owner app
- Auth and permission: as `listStockLevels`.
- Request: path `outletId`, `itemId`.
- Response: 200, `result` is one `StockLevel`.
- Errors: 401, 403, 404 `E-220001` the item is not in the catalogue or has no stock level in this outlet.
- Rules: allowed for a lapsed tenant.
- Status: Proposal (O1).

### setLowStockThreshold

- Method and path: `PUT /api/outlets/{outletId}/stock-levels/{itemId}/low-stock-threshold`
- Tag: stock
- Caller: web back office
- Auth and permission: session cookie. `stock.manage`, and the outlet in scope.
- Request: path `outletId`, `itemId`. Body `LowStockThresholdUpdate`.
- Response: 200, `result` is the updated `StockLevel`.
- Errors: 401, 403, 404 `E-220001`, 409 `E-220002` the item is not stocked, 400 `E-220003` the value is negative or has too many decimals, tenant read-only (shared block 10 code, not assigned yet).
- Rules: creates the level row at zero when it does not exist. Setting a threshold at or above the current on-hand does not raise a push by itself. The push is raised only when a later movement crosses the threshold downward. Writes by a read-only tenant wait on the billing question.
- Status: Proposal (O1).

### listStockAlerts

- Method and path: `GET /api/stock-alerts`
- Tag: stock
- Caller: owner app, web back office
- Auth and permission: bearer token or session. `stock.view`. Returns only outlets in the caller's scope.
- Request: query `outletId` (optional filter), `page`, `pageSize` (default 50, max 200).
- Response: 200, `result` is an array of `StockAlert`, offset paging with a total. Sorted by outlet name, then item name.
- Errors: 401, 403.
- Rules: the levels that are `isLow` across the caller's outlets, negative ones included. This is the list the owner opens after a low-stock push. Allowed for a lapsed tenant.
- Status: Proposal (O1, team item 24).

### listStockMovements

- Method and path: `GET /api/outlets/{outletId}/stock-movements`
- Tag: stock
- Caller: web back office
- Auth and permission: session. `stock.view`, outlet in scope.
- Request: path `outletId`. Query `itemId`, `type` (a StockMovementType), `reason` (a StockReason), `businessDateFrom`, `businessDateTo` (`YYYY-MM-DD`, both inclusive), `cursor`, `limit` (default 50, max 200), `sort` (`-occurredAt` default, `occurredAt`).
- Response: 200, `result` is an array of `StockMovement`. Cursor paging with no total (the ledger grows without bound, team item 20).
- Errors: 401, 403, 404 outlet, 400 invalid query or parameter, 400 invalid cursor (both shared block 10 codes, not assigned yet).
- Rules: this is also the waste log: `type=waste`, optionally with `reason`. Ties in `occurredAt` break on `id` so the cursor cannot skip a row. Allowed for a lapsed tenant.
- Status: Proposal (O1, cursor field names team item 20).

### createStockReceipt

- Method and path: `POST /api/outlets/{outletId}/stock-receipts`
- Tag: stock
- Caller: web back office
- Auth and permission: session. `stock.manage`, outlet in scope.
- Request: path `outletId`. Body `StockReceiptCreate`.
- Response: 201, `result` is an array of `StockMovement`, one per line, type `goods_in`. 200 with the stored movements on a repeat of the same `id`.
- Errors: 401, 403, 404 outlet, 404 `E-220001` an item is unknown, 409 same `id` with other content (shared block 10 code, not assigned yet), 409 `E-220002` an item is not stocked, 400 `E-220003` bad quantity, 400 `E-220004` bad unit cost, 400 `E-220006` lines empty, duplicated or over 200, tenant read-only (shared block 10 code, not assigned yet).
- Rules: one transaction for all lines. Per line, with the level row locked: if on-hand is above zero, new average = (onHand x average + quantity x unitCostAmount) / (onHand + quantity), rounded to 4 decimals. If on-hand is zero or below, new average = unitCostAmount (proposal, new question N4). Each movement stores `documentId` = the receipt `id`. All errors are field errors with a path such as `lines.0.quantity` (team item 19). Writes by a read-only tenant wait on the billing question.
- Status: Proposal (O1, N1, N4).

### createStockAdjustment

- Method and path: `POST /api/outlets/{outletId}/stock-adjustments`
- Tag: stock
- Caller: web back office
- Auth and permission: session. `stock.manage`, outlet in scope.
- Request: path `outletId`. Body `StockAdjustmentCreate`.
- Response: 201, `result` is one `StockMovement` of type `adjustment`. 200 on an idempotent repeat.
- Errors: 401, 403, 404 outlet, 404 `E-220001`, 409 same `id` with other content (shared block 10 code, not assigned yet), 409 `E-220002`, 400 `E-220003` zero delta or too many decimals, 400 `E-220005` reason not allowed for an adjustment or `other` without a note, tenant read-only (shared block 10 code, not assigned yet).
- Rules: the movement uses the current average cost and does not change it. An adjustment of an item that has no average yet gets cost `"0"` (new question N4). Writes by a read-only tenant wait on the billing question.
- Status: Proposal (O1).

### createWasteEntry

- Method and path: `POST /api/outlets/{outletId}/waste-entries`
- Tag: stock
- Caller: web back office. A cashier device may later send the same body as an op (new question N1).
- Auth and permission: session. `stock.manage`, outlet in scope.
- Request: path `outletId`. Body `WasteEntryCreate`.
- Response: 201, `result` is one `StockMovement` of type `waste`, negative delta. 200 on an idempotent repeat.
- Errors: 401, 403, 404 outlet, 404 `E-220001`, 409 same `id` with other content (shared block 10 code, not assigned yet), 409 `E-220002`, 400 `E-220003`, 400 `E-220005`, tenant read-only (shared block 10 code, not assigned yet).
- Rules: the cost is the average at apply time, so `totalCostAmount` is the value lost. Waste may take on-hand below zero. It is written and flagged, not refused. A free staff meal is booked with reason `staff_meal` (O6 recommendation). Writes by a read-only tenant wait on the billing question.
- Status: Proposal (O1, O6, N1, N3).

### createStockCount

- Method and path: `POST /api/outlets/{outletId}/stock-counts`
- Tag: stock
- Caller: web back office
- Auth and permission: session. `stock.manage`, outlet in scope.
- Request: path `outletId`. Body `StockCountCreate`.
- Response: 201, `result` is the `StockCount` with its lines. 200 on an idempotent repeat.
- Errors: 401, 403, 404 outlet, 404 `E-220001`, 409 same `id` with other content (shared block 10 code, not assigned yet), 409 `E-220002`, 400 `E-220003`, 400 `E-220006`, tenant read-only (shared block 10 code, not assigned yet).
- Rules: in one transaction, per line: read on-hand as `expectedQuantity`, compute `difference` = counted minus expected, and write one `count` movement of that delta at the current average. A zero difference writes no movement. After the transaction on-hand equals the counted quantity. The recorded difference is fixed. Sales that sync late deduct afterwards and do not alter it. Single step with no saved draft (new question N6). `pendingDeviceCount` is the number of devices of the outlet with unsynced ops at that time, so the back office can warn that a sale made before the count and synced after it is deducted twice. Writes by a read-only tenant wait on the billing question.
- Status: Proposal (O1, N6).

### listStockCounts

- Method and path: `GET /api/outlets/{outletId}/stock-counts`
- Tag: stock
- Caller: web back office
- Auth and permission: session. `stock.view`, outlet in scope.
- Request: path `outletId`. Query `businessDateFrom`, `businessDateTo`, `cursor`, `limit` (default 50, max 200). Sorted newest first.
- Response: 200, `result` is an array of `StockCount` with empty `lines`. Cursor paging, no total.
- Errors: 401, 403, 404 outlet, 400 invalid query or parameter, 400 invalid cursor (both shared block 10 codes, not assigned yet).
- Rules: allowed for a lapsed tenant.
- Status: Proposal (O1).

### getStockCount

- Method and path: `GET /api/outlets/{outletId}/stock-counts/{stockCountId}`
- Tag: stock
- Caller: web back office
- Auth and permission: `stock.view`, outlet in scope.
- Request: path `outletId`, `stockCountId` (uuid).
- Response: 200, `result` is one `StockCount` with all its lines.
- Errors: 401, 403, 404 outlet, 404 `E-220001` no such count in this outlet (the same code, no separate one).
- Rules: allowed for a lapsed tenant.
- Status: Proposal (O1).

## Error codes (block 22)

| Code | Status | When |
|---|---|---|
| `E-220001` | 404 | The item, ingredient or count does not exist in this tenant and outlet. |
| `E-220002` | 409 | The item is not stocked (`isStocked` false and no recipe). |
| `E-220003` | 400 | A quantity or threshold is zero where non-zero is needed, negative where not allowed, or has more than 3 decimals. |
| `E-220004` | 400 | A unit cost is negative or has more than 4 decimals. |
| `E-220005` | 400 | The reason does not fit the operation, is `refund`, or `other` has no note. |
| `E-220006` | 400 | Lines are empty, over the limit, or name an item twice. |

A client id reused with another body, invalid query or parameter, invalid cursor and tenant read-only use shared block 10 codes, not assigned yet. Permission refusals use the auth block codes.

## Events for the owner app

One push event, `low_stock`, goes with team item 24 (a push carries only the event type, the app loads the data after a tap). A movement raises it when it takes `onHand` from above the threshold to at or below it, and the level has a threshold. It is raised once per crossing and re-armed when on-hand rises above the threshold. The sender and the job are in the push area. Going negative with no threshold raises nothing (new question N9).

## Open questions

| Id | Question | Decides | Operations waiting |
|---|---|---|---|
| O1 | Review of the first slice of stock records: field set, movement types, permission strings. | Owner | all 11 |
| O6 | Employee discount and free staff meals: is `staff_meal` waste the way to book them? | Owner | createWasteEntry |
| O7 | What a blocked device may still push, beyond sales already made. | Owner | sale deduction |
| Q4b | Lapse timings: read-only starts after the grace period. | Owner | the five write operations, through the billing question below |
| Item 18 | Rounding rule for fractional costs and the number of decimals of `unitCostAmount`. | Team | createStockReceipt, sale deduction |
| Item 20 | Names of the paging fields in `meta`. | Team | all lists |
| N1 | Which stock writes may a cashier device do offline (waste, count, goods in)? The owner decided only that refunds, catalogue edits and staff management are online-only. | Owner | createWasteEntry, createStockCount, createStockReceipt |
| N2 | Catalogue N6 decides what an ingredient is. Until then `itemId` names either an item or an ingredient. | Owner (catalogue N6) | every operation |
| N3 | Is the waste and adjustment reason list a fixed enum (as drafted) or editable per tenant? | Team | createWasteEntry, createStockAdjustment |
| N4 | Average cost when on-hand is zero or below at a receipt (drafted: the new price), and cost of a movement before any receipt (drafted: `"0"`). Or use a cost in the catalogue? | Team | createStockReceipt, createStockAdjustment, sale deduction |
| N5 | Is the sale line cost filled by the server at ingest (drafted) or by the device from a pulled average? | Team (with sync) | sale deduction |
| N6 | Does a stock count need a saved draft over several hours and several staff, or is one submit enough (drafted)? | Team | createStockCount |
| N7 | Are transfers between outlets in release 1? Research names them, the release 1 list does not. Left out. | Owner | none yet |
| Billing area, writes by a read-only tenant | Which writes a read-only tenant may still do. Owned by the billing area. Stock cites it and keeps no copy. | Owner | the five write operations |
| N9 | Should a negative item raise the low-stock push when it has no threshold? | Team | the `low_stock` event |
| N10 | Does the cashier app show on-hand or sold-out? Drafted: no, stock is not pulled to devices. | Owner | sync pull |
| N11 | Cost fields (`averageCostAmount`, `unitCostAmount`, `totalCostAmount`, `averageCostAfterAmount`, `differenceCostAmount`, `totalDifferenceCostAmount`) are null without the one cost permission `costs.view`, which the Owner and Manager templates hold (C3). Does the owner confirm? | Owner (with O1 roles) | every read operation |
| N12 | Cost at which a refunded item returns to stock: the original line cost (drafted, as the sales-refunds draft says) or the current average. The return recomputes the average as `goods_in` does (C61). | Team (with refunds) | sale deduction, refund |
| N13 | How a refund line with `stockAction` `waste` is written: a `refund_return` row and a `waste` row of equal quantity (drafted), or one `waste` row with a zero delta. | Team (with refunds) | sale deduction, refund |
| N14 | The sale line copies the modifier ingredient deltas it used, and stock reads them from the line, so a sale applied late never uses changed deltas (C62). Tied to the catalogue question N4 on versioning ingredient deltas. | Team (with catalogue and sync) | sale deduction |

## Overlaps

- Catalogue: `isStocked`, base unit, item name, recipe version id and ingredient quantities are read here and owned there. What an ingredient is waits on catalogue N6 (N2 here). The modifier deltas are N14. Whether the threshold is better placed on the item is for the items area.
- Sync: the sale op and its idempotency, the modifier `ingredientDeltas` on the sale line, the `pendingOperationCount` of each device's last push (behind `StockCount.pendingDeviceCount`), any waste or count op (N1), the stock deltas that commute, and which ops a blocked device may push (O7). The `(saleLineId, itemId)` key is described here, the op shape is not.
- Sales: the line snapshot of cost and recipe version, and the staff member on a sale.
- Refunds: the refund line `stockAction` is owned there. Stock owns the movement types and the `refund` reason, and writes the movements for it (N12, N13).
- Reports and dashboards: stock value, theoretical against actual usage, waste totals and the owner dashboard read the ledger. Movements carry `businessDate`, `totalCostAmount` and `reason` for that. Exports are theirs.
- Push notifications: the `low_stock` event, token registration and the sender.
- Outlets: the outlet path parameter, the 404 for an unknown outlet and the business-day cut-off that gives `businessDate`.
- Roles and permissions: the strings `stock.view`, `stock.manage` and `costs.view`, and what each template gets.
- Billing: the owner question on writes by a read-only tenant and the shared block 10 read-only code.
- Shared block 10: the codes for invalid query or parameter, invalid cursor and a client id reused with another body.
