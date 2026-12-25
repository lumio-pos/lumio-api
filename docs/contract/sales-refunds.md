# Sales reads and refunds contract draft

Release 1, built. Shared rules (path prefix, envelope, shared failures, paging, money and dates, outlet scope, read-only tenant, cost fields, credentials, error blocks) are in `conventions.md`. This area uses error block `40`.

## Scope

- Back office and owner app list and read sales that cashier devices pushed. Sales are created only by sync, so this area has no create, edit or delete of a sale. Basis: sync decision of 11 December 2026 (Q15), sales are immutable facts (`research/sync.md`).
- List filters: outlet, business date range, shift, staff member, tender, order number, receipt number, device and status. Proposal (O1.SAL).
- Sale detail returns the sale with its line snapshots, its tenders and its refunds. Basis: `client-needs.md` "Sale line snapshots". Field names are those of the sync push (`sync.md`), plus the server fields listed below.
- Refunds are linked to the original sale, pay back one tender, move cash in an open shift when the tender is cash, and either return stock or book waste. Basis: Q13 (10 December 2026) and `client-needs.md` "Refunds". The rest of the refund design is a proposal.
- A refund is made in the web back office, and also in the cashier app, by a staff member whose role has the refund permission. The web back office uses `createRefund`. A till needs no PIN and no approval: it queues every refund it made as `refund.create`, with and without internet (`sync.md`, "How a till refunds"; owner decision of 24 December 2026, LUM-289). `createRefund` still takes a device with a PIN. Basis: owner decisions of 18 December 2026 (C25) and 23 December 2026 (LUM-129).
- A device refunds only a sale of its own outlet. Proposal (C17): a cash refund on a device also needs an open shift on that device, and the cash leaves that shift.
- A sale that arrives with a problem is listed and flagged (`SaleFlag`), never hidden. Only a quarantined op, which holds no sale, is not listed. Proposal (C10, C67, C68).
- Who may refund is a role permission. No supervisor approval exists: a role without the permission is refused. Basis: decided on 17 December 2026. Proposal (O1.ROL): `sales.view` and `sales.refund`.
- Proposal (O1.SAL): there is no void operation. A sale is created only after payment, so a cart cancelled before payment never reaches the server. A void after payment is a refund with a reason. Basis: `research/fnb-and-retail-logic.md` "When stock is deducted, voids and negative stock" (assessment), Q20.
- A swap of goods and a wrong payment method are each a refund and a new sale ("Swap of goods" and "Wrong payment method").
- Out of scope: sync push and pull, stock endpoints, shifts and till close, reports and export, tender configuration.

## Resources

All money fields are JSON integers with `format: int64`, in whole rupiah, unless the table says decimal string. Field names are camelCase. See `conventions.md`, "Money, quantities, dates and names".

### Enums

`TenderKind` is defined in `selling-settings.md`. `DiscountKind`, `DiscountScope`, `DiscountOrigin` and the tax type are used as in `sync.md`.

`SaleStatus`. Stored on the sale and updated by each refund.

| Value | Meaning |
|---|---|
| `paid` | No line of the sale is refunded. |
| `partially_refunded` | At least one line quantity is refunded and some quantity remains refundable. |
| `refunded` | Every line quantity is refunded. |

`RefundReason`. Proposal (C55): a fixed enum.

| Value | Meaning |
|---|---|
| `customer_returned` | The customer brought the goods back. |
| `wrong_item` | The wrong item was sold or served. |
| `quality_issue` | The item or drink was spoiled or defective. |
| `cashier_error` | The sale was keyed wrongly. |
| `other` | Any other reason. `createRefund` then requires `note`. |

`SaleFlag`. Proposal (C10, C67, C68). Server field. A flag marks a sale that the server accepted and the owner should look at. Each reason code is a block 40 code below, or the shifts area code `E-150010`.

| Value | Meaning |
|---|---|
| `unknown_reference` | The sale names an item, tender, staff member or shift that the server does not know. Reason codes `E-400009`, `E-400010`, `E-400011` and `E-150010`. |
| `receipt_number_reused` | Another sale of this device already uses the receipt number. Reason code `E-400012`. |
| `totals_mismatch` | The totals of the sale do not add up, reason code `E-400013`. Or its stock deduction or the cost of a line is beyond what the ledger holds, reason code `E-400014` (stock.md, "Sale deduction at payment"). |
| `staff_lacked_permission` | The role of the staff member lacked a permission the sale needed, such as a manual discount, when the server received it, so a role changed since can cause the flag (C10). No reason code. |
| `clock_out_of_range` | `soldAt` is in the future or older than the 7-day lock (C68). No reason code. |

`RefundFlag`. Server field. A flag marks a pushed refund that the server stored and the owner should look at. It has no reason code. Settled by the session on 23 December 2026 (LUM-140).

| Value | Meaning |
|---|---|
| `quantity_exceeded` | More units were refunded than were left on a line. The money counts in full, the units, the tax, the cost and the stock only once. |
| `totals_mismatch` | An amount is more than 1 rupiah from the rule of `RefundLineCreate`, or the stock is beyond what the ledger holds. |
| `unknown_reference` | The shift is unknown, or another till opened it. |
| `staff_lacked_permission` | The role of the staff member lacked `sales.refund` when the server received the refund, so a role changed since can cause the flag. |
| `clock_out_of_range` | `refundedAt` is more than 5 minutes after the time the server received the refund, or more than 7 days before. |

`StockAction`. Proposal (C28): the staff member picks it per refund line.

| Value | Meaning |
|---|---|
| `return_to_stock` | The goods go back on the shelf or the ingredients are reusable. The stock ledger reverses the deduction of the refunded quantity at the unit cost of the `sale` row (C61). On a sale line with `isPassThrough` true, the money came back to the shop. |
| `waste` | The goods or the made drink are lost. Stock stays deducted. One `waste` movement with the reason `refund` and a quantity delta of 0 records the quantity in `wastedQuantity` and its cost at the unit cost of the `sale` row (C87, C116). On a sale line with `isPassThrough` true, the money is gone. |

### Sale and SaleSummary

`Sale` is `SaleCreatePayload` of `sync.md` (with its `SaleLine`, `SaleLineModifier`, `SaleLineDiscount`, `SaleTax` and `SaleTender`) plus the server fields below. The sale totals the device sends (`itemsAmount`, `discountAmount`, `taxAmount`, `totalAmount`, `changeAmount` and the line `netAmount`) are kept so the server can compare them with its own sum and flag `totals_mismatch`. The refundable amount of a line starts from the line `totalAmount` (C27).

Server fields on `Sale`:

| Field | Type, format | Required, nullable | Meaning |
|---|---|---|---|
| `outletId` | string, uuid | required | Outlet of the sale. Comes from the enrolment of the `createdEpoch` of the op that carried the sale (`sync.md`, C115). |
| `deviceId` | string, uuid | required | Device that sold it. Comes from the device credential of the push. |
| `staffName` | string | required, nullable | Name of the staff member now. Null when the tenant has no profile with `staffId`. Settled by the session on 25 December 2026 (LUM-117). |
| `deviceName` | string | required | Name of the device now. Settled by the session on 25 December 2026 (LUM-117). |
| `businessDate` | string, date | required | Business date computed at ingest from the outlet time zone and cut-off. |
| `receivedAt` | string, date-time | required | Time the sale was ingested. |
| `status` | `SaleStatus` | required | Refund state. |
| `flags` | array of `SaleFlag` | required | Problems the server accepted and flagged at ingest. Empty when none. |
| `refunds` | array of `RefundSummary` | required | Refunds of this sale, oldest first. May be empty. |

Server fields on each line of `Sale`:

| Field | Type, format | Required, nullable | Meaning |
|---|---|---|---|
| `costAmount` | string, decimal | nullable | Cost of the whole line when the server stored the sale: the average cost, or the typed cost before goods were received. Null when it is unknown (stock.md, "Cost of a unit") and on a line with `isPassThrough` true. Cost field rule: `conventions.md`, "Cost fields" (C3, permission `costs.view`). |
| `refundedQuantity` | integer, int32 | required | Quantity refunded so far, a whole number. |
| `refundedAmount` | integer, int64 | required | Amount refunded so far, by the rule of `RefundLineCreate` for `refundedQuantity`. A pushed refund can have paid back another amount, and is then flagged. |

`SaleSummary` is one row of the sale list. It carries the sync fields `id`, `shiftId`, `staffId`, `soldAt`, `orderNumber`, `receiptNumber`, `discountAmount`, `taxAmount`, `totalAmount` and `tenders` (as `SaleTenderSummary`), and the server fields `outletId`, `deviceId`, `staffName`, `deviceName`, `businessDate`, `status` and `flags`.

`SaleTenderSummary`: the `SaleTender` fields `tenderId`, `kind`, `name` and `amount`.

### RefundSummary

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Refund id. |
| `saleId` | string, uuid | required | | Sale refunded. |
| `outletId` | string, uuid | required | | Outlet of the sale. |
| `businessDate` | string, date | required | | Business date of the refund, not of the sale. |
| `createdAt` | string, date-time | required | with offset | When the refund was made: the server clock for `createRefund`, and the till clock for one that a till pushed. |
| `reason` | `RefundReason` | required | | Reason. |
| `kind` | `TenderKind` | required | | Kind of tender paid back. |
| `totalAmount` | integer, int64 | required | >= 0 | Amount paid back. 0 when the refund holds only free lines. It holds the money that passed through, which `refundAmount` of the reports leaves out when it came back. |
| `taxAmount` | integer, int64 | required | >= 0 | PBJT inside `totalAmount`. The server takes it from the tax of the refunded lines in the same proportion as their amounts (C97). |
| `staffId` | string, uuid | required | | Staff member who refunded. |
| `flags` | array of `RefundFlag` | required | | Problems the server flagged on a pushed refund, in alphabetical order. Empty when none, and always for `createRefund`. |
| `staffName` | string | required | | Name of the staff member at the refund. |
| `tenderId` | string, uuid | required | | Tender record paid back. |
| `tenderName` | string | required | | Tender name now. |

### Refund

Everything in `RefundSummary`, plus:

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `shiftId` | string, uuid | nullable | | Shift whose cash or totals the refund moved. Null for a non-cash refund without a shift. |
| `deviceId` | string, uuid | nullable | | Cashier device that made the refund. Null when the back office did. |
| `note` | string | nullable | max 500 chars | Free text. `createRefund` requires it when `reason` is `other`. |
| `referenceNumber` | string | nullable | max 64 chars | Reference of the pay-back, for matching. |
| `lines` | array of `RefundLine` | required | min 1 | Refunded lines. |

### RefundLine

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `saleLineId` | string, uuid | required | | Line of the sale. |
| `itemName` | string | required | | Item name copied from the sale line. |
| `quantity` | integer, int32 | required | minimum 1 | Quantity refunded, a whole number. As the till sent it, so a refund flagged `quantity_exceeded` can name more units than were left. |
| `amount` | integer, int64 | required | >= 0 | Amount refunded for this quantity. 0 for a free line. For a refund that a till pushed, the amount as the till sent it. |
| `stockAction` | `StockAction` | required | | Stock effect. |
| `costAmount` | string, decimal | nullable | | The share of the cost of the sale line, so the refunds of a line add up to it (`stock.md`, "Cost of a unit"). Null when the sale line has no known cost. Cost field rule as on the sale line. |

### RefundCreate

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Refund id made by the client. Creating a record: `conventions.md`. |
| `staffId` | string, uuid | nullable | | Staff member signed in on the device who refunds. Required from a device caller. From the back office it must be null, and the signed-in account is the staff member. Proposal (C99). |
| `staffPin` | string | nullable | 6 digits | PIN of `staffId`. Required from a device caller, refused from the back office. The server never logs it and never stores it. Proposal (C99). |
| `reason` | `RefundReason` | required | | Reason. |
| `note` | string | nullable | max 500 chars | Required when `reason` is `other`. |
| `lines` | array of `RefundLineCreate` | required | min 1, no sale line twice | Lines to refund. |
| `tenderId` | string, uuid | required | enabled at the sale's outlet | Tender to pay back. |
| `referenceNumber` | string | nullable | max 64 chars | Reference of the pay-back. |
| `shiftId` | string, uuid | nullable | required from a device, and when the tender is `cash` | Open shift that carries the cash movement. Proposal (C17): from a device it must be an open shift on that device. From the back office the shift is open at the sale's outlet. |

### RefundLineCreate

| Field | Type, format | Required, nullable | Constraints | Meaning |
|---|---|---|---|---|
| `saleLineId` | string, uuid | required | | Line to refund. |
| `quantity` | integer, int32 | required | minimum 1, at most what remains | Quantity to refund, a whole number. |
| `stockAction` | `StockAction` | required | | Stock effect of this line. |

The client sends quantities, never amounts. Proposal (C27): the server computes each line amount from the running total of the line, as follows.

  Settled by the session on 21 December 2026 (LUM-63), as the following points:
  - The amount is a running total, not a share rounded alone. With `T` the line `totalAmount`, `Q` the units sold, `p` the units refunded before and `q` the units of this refund, `A(k)` is `T * k / Q` rounded half up, and the amount of the refund line is `A(p + q) - A(p)`. It is never negative, `A(Q)` is `T`, and so the refunds of a line add up to the line total exactly, however the quantity is split. For example, 3 units for 10.000 refunded one by one are 3.333, 3.334 and 3.333. The draft rule (round each share, the last quantity takes the rest) could make the last refund negative: a line of 2 sold in 4, refunded one at a time, gives 1, 1, 1 and then -1.
  - A line that was free (`totalAmount` 0, for example a 100 percent discount) can be refunded: its amount is 0, the refund `totalAmount` may be 0, and the stock still moves. A refund that pays back 0 in cash writes no cash movement and does not change the shift, and it still names a shift, the one rule for every cash refund.
  - Only the quantity of the line limits a refund. A line of a flagged sale whose `quantity` is 0 or less has nothing to refund, so any quantity on it is 409 `E-400004`. A negative `totalAmount` counts as 0. The amount follows the lines and never `totalAmount` of the sale, so a sale flagged `totals_mismatch` whose lines add up to more than the customer paid can be refunded for more than was paid: the flag is the owner's warning, and a manager can still take goods back.
  - The tax of a refund line (C97) is worked out from the running amount the same way, `round_half_up(A(k) * X / T)` for `X` the tax inside the line, so it is never above the amount of its line and all refunds of a line take out `X` exactly. `X` is the line `totalAmount` less `netAmount` for a taxed line of a bill that added the tax on top. For a bill whose prices held the tax, the tax of the sale is split over the taxed lines by their `netAmount` with the largest remainder of `sync.md` ("Split across lines"), and `X` is held to 0 up to `T`. An untaxed line has 0. In the second case the split is the server's and may differ by a rupiah from the till's own rounding. It changes only `taxAmount`, never the amount paid back. The line `totalAmount` is stored on the sale with the price mode it was billed with (`isTaxInclusive`), so a refund never reads the current tenant switch. The refund `taxAmount` is the tax inside the refunded line amounts, in the same proportion.

## Operations

Read `conventions.md`, "Envelope, errors and request id", "Shared failures", "Paging and sorting", "Outlet scope", "Read-only tenant", "Cost fields" and "Credentials and permissions" once for every operation below. Tags: `listSales` and `getSale` use `sales`, the others use `refunds`. Every read needs `sales.view` (Proposal, O1.ROL), is limited to the outlets in the caller's scope, and is allowed in every subscription state, because a read-only tenant keeps reports and export (`CLAUDE.md`, "Fixed"). `createRefund` needs `sales.refund`. A device credential also reads `listSales` and `getSale`, and only the sales of its own outlet (C106). The server does not know who is signed in on the till, so the till shows sales only to a staff member whose role has `sales.refund` or `sales.view`. `listRefunds` and `getRefund` are for the back office and the owner app. The owner app is read-only (`CLAUDE.md`, "Fixed"), so it never calls `createRefund`.

### listSales

- Method and path: `GET /sales`
- Caller: web back office, owner app. The cashier device while online, to find a sale to refund (C106).
- Request: query parameters, all optional.
  - `outletId` uuid.
  - `businessDateFrom`, `businessDateTo` date, both inclusive.
  - `shiftId` uuid, `staffId` uuid, `deviceId` uuid.
  - `tenderId` uuid, `tenderKind` `TenderKind`. A sale matches when any of its tenders matches.
  - `orderNumber` string. Exact match, ignoring case. Not unique.
  - `receiptNumber` string. Exact match. Unique per device only, so several sales can match.
  - `status` `SaleStatus`.
  - `sort` enum `soldAt` or `-soldAt`, default `-soldAt`. Ties break by `id`.
  - `limit` and `cursor` as in `conventions.md`, "Paging and sorting" (cursor list, no total).
- Response: 200, `result` is an array of `SaleSummary`.
- Errors: `invalid_cursor`, and `invalid_query` for an invalid filter value, for example `businessDateFrom` after `businessDateTo`. The message names the parameter. `field` is the parameter, as in every list (`conventions.md`, "Shared failures").
- Rules:
  - A filter on `orderNumber` or `receiptNumber` needs `outletId` or a business date range with it.
  - Business dates are the stored `businessDate`, never converted by the client.
  - A sale appears after its push is acknowledged, flagged or not. A quarantined op holds no sale and is not listed.
  - The database needs an index per filter used with `outletId`. A list with no outlet and no date range is allowed and is bounded by `limit`.
  - Settled by the session on 21 December 2026 (LUM-62):
    - A device is its own scope. Its outlet counts as `outletId`, so it may filter on `orderNumber` or `receiptNumber` alone. Another `outletId` is refused with 403 `E-180002`, and a `deviceId` of another outlet finds nothing. A user is refused the same way for an outlet outside the outlets the user works in, and a user who works in every outlet reads archived outlets too.
    - A value that is not valid is `invalid_query`, and its message names the parameter. The message of the missing outlet or date range names `orderNumber` or `receiptNumber`.
    - `tenderId` and `tenderKind` together match one payment of the sale, not two. A sale with several payments is listed once.
    - The cursor stays `<time>~<id>` with no direction. Send a cursor only with the sort it came from.
    - `flags` lists the flags of the sale in alphabetical order. The reasons behind them are not shown.
    - A device with a lapsed offline window (locked) and a read-only tenant can read. A revoked device is refused with 403 `E-170005`. A read does not count as contact for the device.
    - Indexes: `(tenant, soldAt, id)` for the newest page of a caller who works in every outlet, `(tenant, outlet, soldAt, id)` for one outlet and the filters that follow the order, `(tenant, outlet, businessDate)` for the day close and the reports, which read one business date of one outlet, `(tenant, receiptNumber)`, `(tenant, outlet, orderNumberKey)`, and `(tenant, businessDate, outlet, soldAt, id)` for the sales and refunds export of the reports (the same index on `refund`, with `createdAt`), which reads the rows of a range of dates in the order of the file. A range of business dates with the newest page first is served by the `soldAt` indexes, which the planner prefers, so a range far in the past reads and discards the newer rows (about 120 ms on 300000 sales in one outlet).
    - `orderNumberKey` is a stored column of the sale, the first 64 characters of the order number in lower case, and it is not in any response. Row-level security keeps the planner from using an index on `lower(order_number)`, because `lower` is not leakproof, and a plain equals on a column is. The filter compares the key first and the whole number after it. The order number is kept up to 1000 characters (`sync.md`), so the key holds only 64 of them, to stay far under the size of a btree entry. Measured on 300000 sales in one tenant, as the app role under row-level security, the index is used with an outlet (under 0.1 ms) and without one, with a range of business dates (1.2 ms for the last 7 days, 0.5 ms for a range of 100 years). Settled by the session on 21 December 2026 (LUM-62).
    - A filter with a rare `tenderKind`, `tenderId` or `status` walks the sale index until the page is full, and a rare tender reads `sale_tender` in full (about 20 ms for 300000 payments). An index on the payments waits until a tenant needs it.
- Status: Proposal (O1.SAL).

### getSale

- Method and path: `GET /sales/{saleId}`
- Caller: web back office, owner app, cashier device while online (C106).
- Request: path parameter `saleId`, uuid.
- Response: 200, `result` is `Sale`.
- Errors: 404 `E-400001`: no such sale for this tenant, or the sale is in an outlet outside the caller's scope. The two cases look the same.
- Rules: returns the snapshots as pushed. `staffName`, `deviceName` and the `tenderName` of each refund are the names now. No other rename or price change shows. Settled by the session on 25 December 2026 (LUM-117). `lines[].refundedQuantity`, `refundedAmount` and `refunds` show the refund state.
  - Settled by the session on 21 December 2026 (LUM-62): the read is done in one transaction. `lines` are in the order of `position`, then `id`. `lines[].costAmount` is null for a caller without `costs.view`, always for a device, and when the cost is unknown. A rate or a percent has no trailing zero (`12.5`, `10`). `refunds` lists the refunds of the sale oldest first, for every caller, and `refundedQuantity` and `refundedAmount` of a line count them (LUM-63). `feeAmount` of a tender is not shown. `costAmount` is the cost of the whole line, so it has no cap of 9 whole digits: 3 units at a cost of Rp 500,000,000 each give `"1500000000"`.
- Status: Proposal (O1.SAL, O4, O6).

### createRefund

- Method and path: `POST /sales/{saleId}/refunds`
- Caller: web back office, and the cashier device while online (owner decision of 18 December 2026, C25).
- Permission: `sales.refund` (Proposal, O1.ROL: a named exception to `view` and `manage`) held by the role of the staff member who refunds: the signed-in account for the back office, the staff member proved by `staffId` and `staffPin` for a device (C99). The Cashier template includes it, and an owner can take it from a role (owner decision of 24 December 2026, LUM-289). No supervisor approval step exists (17 December 2026).
- Request: path parameter `saleId`. Body `RefundCreate`.
- Response: 201, `result` is `Refund`. A replay of the same `id` with the same body returns 200 and the same `Refund`.
- Errors:
  - 404 `E-400001`: sale not found or outside scope. For a device, a sale of another outlet is outside scope, and so is a sale that no device has pushed yet.
  - 400 `E-400003`: a `saleLineId` is not a line of this sale, or a line is listed twice. `field` is `lines.<n>.saleLineId`.
  - 400 `E-400005`: `tenderId` is unknown or not enabled at the sale's outlet.
  - 400 `E-400006`: `shiftId` is missing, and the tender is cash or the caller is a device.
  - 400 `E-400008`: `reason` is `other` and `note` is missing or null. A blank note is `invalid_body` on `note` (`E-100005`).
  - 400 `invalid_body`: a device caller sent no `staffId` or no `staffPin`, or a back-office caller sent either.
  - 403 `E-160005` wrong PIN, 403 `E-160006` profile locked, 403 `E-160007` profile no longer active in the outlet after a right PIN (a profile that was not active there is `E-160005`), 403 `E-110011` role without `sales.refund` (`staff.md`, "Wrong PINs and locks").
  - 409 `E-400004`: a quantity is above what remains refundable on its line. `field` is `lines.<n>.quantity`.
  - 409 `E-400007`: `shiftId` is not an open shift at the sale's outlet, or, for a device caller, not an open shift on that device.
  - 409 `id_conflict`: `id` was used before with a different body, or is the id of another cash movement.
  - 403 `tenant_read_only`: Proposal (C1): a refund is a write, so a read-only tenant is refused, in the back office and in the cashier app. A refund that a till pushes is stored.
  - 403 `E-160007`: the staff member stopped being active in the outlet of the device between the PIN check and the refund.
  - 403 `E-170005`: the device is revoked.
  - 429 `E-100007`: the device used its 30 PIN checks in 10 minutes. 429 `E-110009`: too many hashes at once. Nothing is counted (`staff.md`, "Wrong PINs and locks").
- Rules:
  - A device caller proves the staff member first: the server checks `staffPin` against the PIN verifier of `staffId` after the body shape, the device state and the read-only check, and before every other rule. The role of the verified staff member must hold `sales.refund`. The PIN is never logged or stored. A refund pays cash out, and a stated `staffId` alone could be forged by anyone holding the device token (C99).
  - One transaction: lock the sale row, check refundable quantities, compute amounts, write the refund and its lines, update the sale `status`, write the audit entry, write the stock ledger rows, write the cash movement. Any failure writes nothing.
  - Online: a device pushes its outbox before it calls, so the sale and its shift are on the server. After the answer it queues `refund.create` with the same id and values, which changes nothing here, and which it can send again after a database restore. The same refund by both ways, in any order, is stored once. Settled by the session on 23 December 2026 (LUM-140).
  - A refund made on a device takes its cash from the open shift of that device. The server writes the cash movement with the id of the refund, and the device gets it at its next pull as a `cash_refund` entity (C106, LUM-140).
  - Partial and full (Proposal, C27): a refund may name any quantity of any lines, as often as needed, until every quantity is refunded. A full refund lists every line with its whole remaining quantity. Sale `status` moves to `partially_refunded` or `refunded`. No time limit after the sale.
  - Amount: computed by the server as described under `RefundLineCreate`.
  - Refund tender: one tender per refund. Proposal (C26): it need not be the tender of the sale.
  - Cash: a cash refund writes a cash-out movement of `totalAmount` in the shift, so expected cash falls. Proposal (C17): from a device the shift is that device's open shift. From the back office the shift is an open shift at the sale's outlet named by the manager, and with none open a cash refund from the back office is refused and the manager pays back with another tender. A non-cash refund writes no cash movement. If `shiftId` is given for a non-cash refund, the refund counts in that shift's tender totals.
  - Business date: Proposal (C2): the refund gets its own business date from the outlet time zone and cut-off at the time of the refund. Sales reports count it on that date, and the sale's own day is not changed. A refund that carries a `shiftId` counts in the day-close totals of the business date of that shift. A refund with no `shiftId` counts in the day close of the refund's own business date (C16).
  - Stock: per line, `return_to_stock` reverses the deduction for the refunded quantity at the unit cost of the `sale` row, and `waste` keeps the deduction and books the cost as waste. Modifier ingredients follow the line.
  - Tenders with a reference number appear in the day-close list so the owner can match them by hand (team item 26).
  - The refund slip carries the original receipt number and no refund number of its own (C72).
  - A refund cannot be edited or deleted. A wrong refund is fixed by the owner outside the API until a later release.
  - Settled by the session on 21 December 2026 (LUM-63), as the following points:
    - `tenderId` is a tender record (C26), on and enabled at the outlet of the sale, and need not be a tender the sale was paid with. The kind of the refund is the kind of that tender. An unknown, off or not enabled tender is `E-400005` on `tenderId`.
    - The shift: `shiftId` is required for cash, and from a device for every tender (`E-400006`). When it is given, for any kind, it must be an open shift of the sale's outlet, from any till, else 409 `E-400007` on `shiftId`, an unknown id included. The shift of the sale itself, its status and its till play no part. A refund by another tender that names a shift stores it and changes no cash.
    - A cash refund of more than 0 writes one cash movement of the kind `cash_refund` in the shift and adds the amount to the cash refunds of the shift, in the same transaction, so the expected cash falls. The movement has the id of the refund (LUM-140). The cashier device learns it at its next pull (`sync.md`, `cash_refund`). A till slip that differs until then is accepted (`shifts-till-close.md`).
    - The till that made the sale gets the refund at its next pull, for every tender (`sync.md`, `sale_refund`).
    - A sale of an archived outlet can be refunded: the money for a sale that happened is still owed. The tender must still be enabled at the outlet.
    - Locks, in this order: the sale, the shift (the lock on its id, then its row), the stock lock of the outlet and the levels. Refunds of one sale run one after another, so two refunds of the last unit give one 201 and one 409 `E-400004`. A push of a till takes the sale, the shift and the levels in the same order for one refund, but it can hold the shift and the stock from an earlier op when it waits. So three cases can wait on each other in a cycle: a push that meets another refund of the same sale at the same moment, a till with a second open shift (flag `second_open_on_device`) whose push takes that shift against a refund that names it, and a push that names the shift of another till while that till pushes. PostgreSQL stops one of the two, and sometimes a stock write that waits for the same outlet too. Each one it stops answers 503 `E-100004` and is safe to repeat (LUM-140, LUM-323). A repeat of an `id` is answered with 200 and the stored refund. A tenant in `read_only` gets 403 `E-100010` first, a repeat included, as for every stock write. The same `id` on another sale is `id_conflict`.
    - The order of the lines in the body does not change the refund, nor its hash.
    - The sale `status` is `refunded` once no line has a quantity left, and `partially_refunded` before. It never returns to `paid`.
    - A refund of the largest sale writes as many stock rows in one request as the sale did, and holds the stock lock of the outlet for that time.
  - Settled by the session on 21 December 2026 (LUM-74), as the following points. The route takes the session cookie with the CSRF token and the device credential, and still refuses the owner-app token, as 401 `E-110006`.
    - The body of a device holds `staffId` and `staffPin`, and a user's holds neither. A device call missing one, a user call holding one, and a `staffPin` that is not 6 ASCII digits are `invalid_body` on the field, in the order `staffId`, `staffPin`. Every rule that the body alone decides (`invalid_body`, `E-400003` for a line named twice, `E-400008`) is checked before any transaction, so a request that can never refund never counts a PIN.
    - A device call runs in this order: the body, the device state (`E-170005`), the read-only state of the tenant (`E-100010`), the PIN (`staff.md`, "Wrong PINs and locks"), then the role (`E-110011`, and `E-160007` after a change in between), then the sale and the rules of the refund. A device refunds a sale of its own outlet only: the sale of another outlet is 404 `E-400001`, after the PIN. The profile must be active, work in the outlet of the device and hold `sales.refund` by its role, the Owner role holding every permission. The first two are part of the PIN check: a profile that is deactivated or works in another outlet answers `E-160005` and counts nothing, whatever the PIN (Settled by the session on 21 December 2026 (LUM-74)).
    - The shift of a device call: any `shiftId` it names, for any tender, must be an open shift of that device, else 409 `E-400007` on `shiftId`, an unknown id included. Any open shift of the device qualifies, so a till flagged `second_open_on_device` may name either. A device names one for every tender, because `refund.create` needs it. Settled by the session on 23 December 2026 (LUM-155). The server never picks the shift: one rule for both callers. The shift is read under the same locks as the close of a push, so a refund never lands on a shift that closes under it, and no flag `ops_after_close` is raised by `createRefund`.
    - The refund stores the device in `deviceId` and the verified staff member in `staffId`. The audit entry names both. A cash movement is created by the verified staff member. A device sees no cost.
    - The hash of an `id` covers `staffId` for a device only, and never the PIN, so a back-office refund keeps the hash it had. A repeat from a device runs the whole check again: it needs the right PIN, counts a wrong one, and gets its 200 with the stored refund only if the profile is still active in the outlet and its role still holds the permission, as a repeat from the back office needs the permission. Another `staffId` for a used `id` is 409 `E-100009`, after its PIN check. Assessment: a repeat without a PIN would let a device token read the refunds of its outlet without a staff member.
    - The till counts the cash of the refund once: its own record and the change of its pull have the id of the refund (`sync.md`, "How a till refunds"). Settled by the session on 23 December 2026 (LUM-140).
- Status: Decided for the callers: the back office and the cashier app while online, by a staff member whose role has the refund permission (owner decision of 18 December 2026, C25). Decided that a till may refund offline too, only in the outlet of the sale, with `refund.create` (owner decision of 23 December 2026, LUM-129). Decided that a till asks for no PIN and records every refund with `refund.create` (owner decision of 24 December 2026, LUM-289). Proposal for the rest.

#### Refund of a service

The refund of a service (`sync.md`, "Money that only passes through") names the amount line, the fee line or both. Settled by the session on 23 December 2026 (LUM-139):

- Amount line, `return_to_stock`: the money came back to the shop, as for a top-up that failed. For a cash withdrawal (tarik tunai) that the customer takes back, the customer hands the cash over, and the till then always sends a `pay_in` of the amount too, with the reason `cash_withdrawal` and the note of the `pay_out` (LUM-155). The refund of "Wrong payment method" has no `pay_in`, because the cash stays with the customer.
- Amount line, `waste`: the money is gone, as for a top-up to a wrong number that the shop pays back, or a transfer for a cash withdrawal that never arrived. There is no `pay_in`.
- Fee line: `return_to_stock` when the supplier charged nothing, so the admin cost comes off again. `waste` when the supplier did charge.
- A service that failed has the reason `other` with the note `Top-up gagal`, and a wrong number has `cashier_error`.
- A cash withdrawal is taken back on the till, because the back office records no `pay_in`.

A top-up of 100000 with a fee of 2500 paid in cash, and a cash withdrawal of 100000 with a fee of 5000. The sales and the drawer are those of the sale and the refund together, and the sales are `totalAmount` less `refundAmount` of `SalesTotals`:

| Refund | Paid back | Sales | `refundAmount` | `passThroughAmount` | Drawer | Sale `status` |
|---|---|---|---|---|---|---|
| Top-up failed, with the fee: both `return_to_stock` | 102500 | 0 | 2500 | 0 | 0 | `refunded` |
| Top-up failed, the fee stays: amount line `return_to_stock` | 100000 | 2500 | 0 | 0 | 2500 | `partially_refunded` |
| Top-up gone, all paid back: both `waste` | 102500 | -100000 | 102500 | 100000 | 0 | `refunded` |
| Only the fee of a top-up that went through: `waste` | 2500 | 0 | 2500 | 100000 | 100000 | `partially_refunded` |
| Cash withdrawal taken back: both `return_to_stock`, `pay_in` 100000 | 105000 by the tender | 0 | 5000 | 0 | 0 | `refunded` |
| Cash withdrawal, the transfer never arrived: both `waste` | 105000 by the tender | -100000 | 105000 | 100000 | -100000 | `refunded` |

### listRefunds

- Method and path: `GET /refunds`
- Caller: web back office, owner app.
- Request: query parameters, all optional: `outletId`, `saleId`, `shiftId`, `staffId`, `tenderKind` (`TenderKind`), `reason`, `businessDateFrom`, `businessDateTo` (the refund's business date), `sort` (`createdAt` or `-createdAt`, default `-createdAt`), `limit` and `cursor`.
- Response: 200, `result` is an array of `RefundSummary`.
- Errors: `invalid_cursor`, `invalid_query`.
- Status: Proposal (O1.SAL).

### getRefund

- Method and path: `GET /refunds/{refundId}`
- Caller: web back office, owner app.
- Request: path parameter `refundId`, uuid.
- Response: 200, `result` is `Refund`.
- Errors: 404 `E-400002` when the refund does not exist or is outside the caller's scope.
- Status: Proposal (O1.SAL).

### Swap of goods

There is no exchange tender (owner decision of 23 December 2026, LUM-129). A swap is a refund and a sale, recorded in one local transaction and queued in this order. Settled by the session on 23 December 2026 (LUM-140):

1. The refund of the returned lines by the cash tender, also when the sale was paid by another one, with the open shift.
2. `sale.create` with the new goods. The value of the returned goods is cash that the customer hands over, so it is part of `tenderedAmount`.

Returned goods of 60,000:

| New goods | Payments of the new sale | `tenderedAmount` | `changeAmount` | Drawer |
|---|---|---|---|---|
| 45,000 | cash 45,000 | 60,000 | 15,000 | -15,000 |
| 60,000 | cash 60,000 | 60,000 | 0 | 0 |
| 80,000, the rest in cash | cash 80,000 | 80,000 | 0 | +20,000 |
| 80,000, the rest by QRIS | cash 60,000 and QRIS 20,000 | 60,000 | 0 | 0 |

The tender totals show the swapped value as cash refunded and as cash paid. The net and the drawer are right. No field links the two: the till writes the old receipt number into `orderNote`, such as `Tukar barang, struk A-000412`. The staff member needs `sales.refund` and `sales.sell`.

### Wrong payment method

A stored sale never changes (owner decision of 23 December 2026, LUM-129). The till records two facts in one local transaction, as one button. Settled by the session on 23 December 2026 (LUM-140):

1. A refund of every line in full by the wrong tender, the one the sale names, with `cashier_error`, `return_to_stock`, the open shift and the `referenceNumber` of the payment.
2. `sale.create` with the same lines, prices, discounts and taxes, new ids, a new receipt number, `soldAt` now and the right tender.

Example: 44,000 was rung as cash and paid by QRIS. Cash gets +44,000 and -44,000, QRIS gets +44,000, and the goods go back and out again.

- The till fills in the tender of the refund, and the cashier picks only the right one. The other way round doubles the error.
- The till offers the button only while the shift of the sale is open on this till. After the close, the difference of that shift shows the mistake. A correction in a later shift would show -44,000 in the first shift and +44,000 in the second, which add up to 0.
- It offers it only for a sale with one payment and no refund, because a refund has one tender.
- `salesCount` is one higher, and `quantity` and `itemsAmount` of the item sales are doubled, because no refund is taken off them. Sales less refunds, PBJT and stock are those of one sale.
- For a cash withdrawal the till sends neither a `pay_in` nor a second `pay_out`, because the cash stays with the customer. The staff member needs `sales.refund` and `sales.sell`.

### Error codes of block 40

| Code | Status | Meaning |
|---|---|---|
| `E-400001` | 404 | Sale not found. |
| `E-400002` | 404 | Refund not found. |
| `E-400003` | 400 | A refund line names a sale line that is not on the sale, or twice. |
| `E-400004` | 409 | Refund quantity is above what remains refundable. |
| `E-400005` | 400 | Tender unknown or not enabled at the outlet. |
| `E-400006` | 400 | A cash refund, or any refund from a device, has no `shiftId`. |
| `E-400007` | 409 | The shift is not open at the sale's outlet. |
| `E-400008` | 400 | `note` is required when the reason is `other`. |
| `E-400009` | flag | Proposal. Flag reason `unknown_reference`: a line names an item that is not in the tenant. |
| `E-400010` | flag | Proposal. Flag reason `unknown_reference`: a payment names a tender that is not in the tenant. |
| `E-400011` | flag | Proposal. Flag reason `unknown_reference`: the sale names a staff member that is not in the tenant. |
| `E-400012` | flag | Proposal. Flag reason `receipt_number_reused`: the receipt number is already used on this device by another sale. |
| `E-400013` | flag | Proposal. Flag reason `totals_mismatch`: the totals do not add up. |
| `E-400014` | flag | Flag reason `totals_mismatch`: the stock the sale takes out, or a cost of it, is more than the stock records can hold, so the sale took no stock out. Settled by the session on 21 December 2026 (LUM-60). |

The last six codes have no HTTP status and refuse nothing. Each is the reason behind a `SaleFlag` of a sale that ingest accepted. The server keeps it with the flag. `pushOperations` reports only the flag value in `flags` of the result, as a `SyncOperationFlag` (`sync.md`). An unknown shift uses `E-150010` of the shifts area and the same flag `unknown_reference`. The flags `staff_lacked_permission` and `clock_out_of_range` have no code.

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids this file used to the rows there.

| Local id | Row in `questions.md` |
|---|---|
| O1 | O1.SAL, and O1.ROL for the permission names |
| R2 | C26 |
| R3 | C27 |
| R4 | C55 |
| R5 | C28 |
| R6 | C1 |
| R7 | C2 |
| R8 | C72 |
| R9 | C3 |
| R10 | C99 |
| R11 | C106 |
| O4 | O4 |
| O6 | O6 |
| O7 | O7 |
| C17 | C17 |
| Selling settings N11 | C97 |
| Void | O1.SAL |
| Q21 | Q21 |
| 18 | 18 |
| 20 | 20 |
| 22, 23 | 22 and 23 |
| LUM-A-29 | no row. Validation 400 and conflict 409 are in `conventions.md`, "Envelope, errors and request id". |
