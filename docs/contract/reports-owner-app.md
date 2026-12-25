# Reports, owner app and client delivery contract draft

Release 1, built. Error block `60`, so codes read `E-60nnnn`. Paths, the envelope, shared failures, paging, money and date formats, outlet scope and the read-only tenant rule are in [conventions.md](conventions.md) and are not repeated here.

## Scope

- Report endpoints of the web back office: take plain business dates and an optional outlet, apply the outlet cut-off on the server, return a business date per row, except the cash summary, which adds up the range per reason (team item 21, working default). Which reports exist and which fields they carry is a proposal. The reports are the sales summary, the item sales, the cash summary, the list of cash records and the net profit, plus the day-close report of the shifts area. No tender, hour or staff report. The cash summary and the list of cash records are settled by the session on 23 December 2026 (LUM-137). The net profit is decided by the owner on 23 December 2026 (LUM-129).
- Report export (Fixed 10 December 2026: "reports and export stay available" to a lapsed, read-only tenant). Besides the sales summary and the item sales it exports a list of sales and refunds, one row for each sale line and refund line (C95). Settled by the session on 21 December 2026 (LUM-73).
- Rollups: no endpoint. Daily rollup rows per tenant, outlet and business date (team item 6, `research/client-needs.md`, "Rollups, day close and stale devices") feed the reports. The contract shows them only as `dataAsOf` on report and dashboard bodies. Proposal (C57): the rollup row of the current business date is updated at ingest, so reports and the dashboard read one source and today is included. Settled by the session on 21 December 2026 (LUM-65): there is no rollup job. Each new sale adds itself to the rows of its outlet and business date, and each new refund to the rows of its own business date, in the transaction that stores it (`daily_sales_rollup` and `daily_item_sales_rollup`), so a sale that is stored is in the rows at once and a sale or refund that is seen twice counts once. A sale the server defers or refuses leaves no figure.
- Owner dashboard for the read-only owner phone app (Fixed 10 December 2026): totals per outlet and for all outlets, as a snapshot and as a live stream. The stream is SSE with a semaphore cap, bearer token only (team items 15 and 27, working defaults).
- Push alerts: token registration endpoints for the owner app (team item 24, working default A). The sender is a background job, not an endpoint. Three alerts: shift closed, low stock, device silent too long.
- Costs not paid from the drawer: enter, list and delete (section Expense).
- Browser error endpoint. Proposal (`lumio-web` O5): the web app sends browser errors to this API, browser errors only, no CSP reports.
- Not drafted: crash report ingest, APK hosting and the installer and update manifest. No release 1 client says it needs an endpoint (questions.md, "Client repos" and "Not release 1"). Certificate pinning needs no endpoint, only a rotation plan with the clients and the reverse proxy (team item 13).
- Out of this area: till close and shift reports, listing single sales, stock endpoints, owner app sign-in and tokens, billing.

## Resources

Names, formats, units and money follow conventions.md, "Money, quantities, dates and names".

### SalesTotals

Sales totals of a group of orders. Proposal (Q21): no cash rounding in release 1, and the amounts follow the bill calculation order of selling-settings.md.

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| salesCount | integer, int32 | required | minimum 0 | Orders counted. Settled by the session on 21 December 2026 (LUM-65): every stored sale counts, a flagged one and one of 0 rupiah included. |
| itemsAmount | integer, int64 | required | | Rupiah, before discounts, at the item prices as entered. For taxed lines it contains PBJT in a sale whose `isTaxInclusive` is true and excludes it when false. Lines of untaxed items hold no PBJT in either mode. For sales without PBJT use `salesExcludingTaxAmount`. Without the money of `passThroughAmount`. |
| discountAmount | integer, int64 | required | | Rupiah, all discounts on these orders, on the same price basis as `itemsAmount`. Settled by the session on 21 December 2026 (LUM-65): no minimum, because ingest keeps a flagged sale as the till sent it and such a sale can carry a negative discount. |
| taxAmount | integer, int64 | required | | Rupiah of PBJT charged, on taxed lines only. A line of an item with `isTaxed` false (null `taxRatePercent`, sync area) adds 0. The same meaning in both price modes. Settled by the session on 21 December 2026 (LUM-65): no minimum, as `discountAmount`. |
| totalAmount | integer, int64 | required | | Rupiah the customers paid for these orders, with PBJT, in both price modes. Gross: refunds are not taken off. Without the money of `passThroughAmount`. |
| salesExcludingTaxAmount | integer, int64 | required | | `totalAmount` minus `taxAmount`: sales without PBJT, the same meaning in both price modes. |
| refundAmount | integer, int64 | required | minimum 0 | Rupiah paid back in refunds whose own business date falls in the group. Without the money of `passThroughAmount`. |
| refundTaxAmount | integer, int64 | required | minimum 0 | Rupiah of PBJT inside `refundAmount`, from taxed lines only. |
| passThroughAmount | integer, int64 | required | | Rupiah of these sales that the shop only hands on (`sync.md`, "Money that only passes through"), less what came back in the refunds of the group. It is in none of the other amounts. No minimum: a date that only got money back is below 0. It adds up every service in both directions: a cash withdrawal counts with the same sign as a top-up, although its money comes in. So it matches no balance. To compare with one, read the rows per service of `listItemSalesReport`. |
| costAmount | string, decimal | required, nullable | pattern `^-?[0-9]+(\.[0-9]{1,4})?$` | Rupiah, the cost of the goods sold, less the cost of the goods that went back to stock (see "Gross profit"). A decimal text, because a cost has 4 decimals and the rows must add up exactly to the sum. Null without `costs.view`. |
| grossProfitAmount | string, decimal | required, nullable | pattern as `costAmount` | Rupiah, the gross profit (see "Gross profit"). Below 0 is a loss. Null without `costs.view`. |
| uncostedAmount | integer, int64 | required, nullable | | Rupiah of the sales, without PBJT and after refunds, whose cost is unknown (see "Gross profit"). It is in no profit figure. Null without `costs.view`. |

Proposal (C2): a refund counts on its own business date, and `totalAmount` stays gross. A report shows gross (`totalAmount`), refunds (`refundAmount`) and net, which is `totalAmount` minus `refundAmount`.

Settled by the session on 21 December 2026 (LUM-65) (C2): a sale counts on its own business date, the one `listSales` filters by, and a refund on the business date on which it was made, which is the date of the server clock, or of the till clock for a pushed refund, and can be later than the date of its sale. A refund adds to the row of its outlet and date, and a date with a refund and no sale has a row with a `salesCount` of 0. Of the fields of a row only `passThroughAmount`, `costAmount`, `grossProfitAmount` and `uncostedAmount` are after refunds. `refundAmount` and `refundTaxAmount` are never negative.

Settled by the session on 23 December 2026 (LUM-139): money came back when a refund line names a line with `isPassThrough` true and has the `stockAction` `return_to_stock`. It lowers `passThroughAmount` on the date of the refund. Everything else that a refund pays back is in `refundAmount`, a marked line with `waste` included, because the shop bears that money. A pushed refund that paid back more than `createRefund` gives for the units that were left counts in `passThroughAmount` only up to that amount. The rest is in `refundAmount`, because the shop bears it (LUM-140). For the same sales and refunds the `netAmount` of the tender totals add up to `totalAmount` minus `refundAmount` plus `passThroughAmount`.

One tenant switch decides whether item prices include PBJT (owner decision of 18 December 2026, selling settings). A report reads the mode stored on each sale (`isTaxInclusive`, sync area), never the current switch, so a range that spans a change of the switch is still right in `taxAmount`, `totalAmount` and `salesExcludingTaxAmount`. Only `itemsAmount` and `discountAmount` then mix two price bases.

### Gross profit

Decided by the owner on 23 December 2026 (LUM-129): the reports show the gross profit, and an unknown cost is never profit. Settled by the session on 23 December 2026 (LUM-141): the rest of this section.

Every figure here is without PBJT and without money that only passes through.

- Income: `salesExcludingTaxAmount` minus the refunds without PBJT, which are `refundAmount` minus `refundTaxAmount`.
- `costAmount`: the cost of the sold lines whose cost is known, less the cost of the refunded units with `return_to_stock`. Units refunded as `waste` keep their cost, because they are lost.
- `uncostedAmount`: the part of the income whose cost is unknown. It is never profit.
- `grossProfitAmount`: the income minus `uncostedAmount` minus `costAmount`.

A sale counts on its own business date and a refund on the date it was made, both at the outlet of the sale. The cost is the one stored with the sale line. A later cost, goods receipt or count changes no past figure. The tax inside a price is split over the lines as a refund splits it.

For a refund line, `counted` is its amount, up to what `createRefund` gives for the units that were left on the sale line. Only a pushed refund can pay back more. `passed` is `counted` on a line with `isPassThrough` true and `return_to_stock`, and 0 on every other line. It is the money that came back.

| Sale line | Taken off the income with a known cost | Taken off `uncostedAmount` | Taken off `costAmount` |
|---|---|---|---|
| `isPassThrough` true | amount minus `passed` | 0 | 0 |
| Cost known | amount minus its tax | 0 | `costAmount` of the refund line with `return_to_stock`, else 0 |
| Cost unknown | amount minus `counted` | `counted` minus its tax | 0 |

So money that is gone is a loss in full: a top-up that is paid back after it went to a wrong number, and a second refund of units that were refunded before, whether their cost is known or not.

What the profit does not show:

- Goods sold before they were received keep the cost known at the sale, so the difference to the price paid later is in no profit figure (example in `stock.md`, "Cost of a unit").
- Stock written off as waste or found missing in a count is in no profit figure.
- A sale stored before these fields existed, or by an older release after a rollback, counts as uncosted for the day and is in none of the three figures of an item. A refund of such a sale made later is costed, so its date shows a loss that did not happen.
- A refund that an older release stores after a rollback counts as uncosted for the day, so it lowers neither the profit nor the cost of its sale. It is in none of the three figures of an item.
- A `totals_mismatch` sale can make the day and its items differ.

### Net profit

Net profit is gross profit less the costs of the shop: the cash records with the reason `expense` and the costs entered in the web back office. Decided by the owner on 23 December 2026 (LUM-129). A sale without a known cost is not in it, so an `uncostedAmount` above 0 means that the real profit is not known in full.

The rest of this section is settled by the session on 23 December 2026 (LUM-142). Each part counts on its own date and outlet:

- Sales and refunds: as in the sales summary, so the gross profit is the same for the same query.
- A cost paid from the drawer: the business date and the outlet of the shift, as in the day close and the cash reports. A record of a shift the server does not hold is left out until the shift arrives.
- An entered cost: its `businessDate`, in full, at its outlet. A date with the rent shows a loss. Read a month and not a day.
- A cost of the whole business: only when no `outletId` is given and the caller works in all outlets. It is never divided over the outlets, so the net profits of the outlets add up to more than that of the business by these costs.

Only the reason `expense` lowers the profit. Buying stock counts through the cost of the goods, and a bank deposit, the money of the owner, change money and a cash withdrawal are not costs. A record with the reason `other` or without a reason, such as one of a till that sends none, does not lower the profit either. The cash reports show it.

### SalesSummaryRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date of the outlet, from the cut-off and the time zone the outlet had when the sale was made. For a refund, the date it was made on. |
| outletId | string, uuid | required | | Outlet of the row. |
| totals | SalesTotals | required | | Totals for that outlet and date. |

### SalesSummaryReport

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDateFrom | string, date | required | | First business date asked. |
| businessDateTo | string, date | required | | Last business date asked, inclusive. |
| rows | SalesSummaryRow[] | required | sorted by businessDate, then outletId | One row per outlet and business date that has a sale or a refund. A date with a refund and no sale has a row with a `salesCount` of 0. A date with neither has no row, and neither has one with only a refund that changes no figure, such as a free item without a cost. (Settled by the session on 21 December 2026 (LUM-65)) |
| grandTotals | SalesTotals | required | | Sum of all rows. |
| dataAsOf | string, date-time | required | | When the rows were read: the time taken just before the snapshot of the read. The rollups are written in the transaction that stores a sale or a refund, so the rows are current at that instant. Sales still on an offline device are not in the rows. Proposal (C15): other reports show only this field. The day-close report lists each device's last sync and flags stale ones. Settled by the session on 21 December 2026 (LUM-65). |

### ItemSalesRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date of the outlet. |
| outletId | string, uuid | required | | Outlet of the row. |
| itemId | string, uuid | required | | Catalogue item. |
| itemName | string | required | max_length 1000 | Name as the till sent it on the latest sale of the item stored that day (snapshot), so a renamed item keeps its old name on old days. Within one sale it is the name of the line with the highest position. It may be empty, because the sync area keeps a till's text as sent. Settled by the session on 21 December 2026 (LUM-65). On a date with no sale of the item it is the name on the sale line that was refunded. Settled by the session on 23 December 2026 (LUM-139). |
| quantity | integer, int64 | required | | Units sold, a whole number. Weighed items are not in release 1 (C19). No minimum: a flagged sale can make it 0 or negative. A line of a recipe or an option is counted under the item sold. Settled by the session on 21 December 2026 (LUM-65). |
| itemsAmount | integer, int64 | required | | Rupiah, before discounts, at the item prices as entered (as `SalesTotals.itemsAmount`). |
| discountAmount | integer, int64 | required | | Rupiah, on the same price basis: the line amount minus the net amount of its lines, order discounts included. No minimum, as `SalesTotals.discountAmount`. Settled by the session on 21 December 2026 (LUM-65). |
| passThroughAmount | integer, int64 | required | | Rupiah of the item that the shop only hands on, less what came back in the refunds made on the date, as `SalesTotals.passThroughAmount`. It is not in `itemsAmount`, and its line is not in `quantity`. A date on which only such money came back has a row with a `quantity` of 0. Settled by the session on 23 December 2026 (LUM-139). |
| costAmount | string, decimal | required, nullable | pattern `^-?[0-9]+(\.[0-9]{1,4})?$` | Rupiah, the cost of the units sold, less the cost of the units that went back to stock on the date, as `SalesTotals.costAmount`. Null without `costs.view`. |
| grossProfitAmount | string, decimal | required, nullable | pattern as `costAmount` | Rupiah, the gross profit of the item (see "Gross profit"). Null without `costs.view`. |
| uncostedAmount | integer, int64 | required, nullable | | Rupiah of the item, without PBJT and after refunds, whose cost is unknown, as `SalesTotals.uncostedAmount`. Null without `costs.view`. |

### ItemSalesTotal

The sales of one item over the dates and the outlets of a range. Added for LUM-165.

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| itemId | string, uuid | required | | Catalogue item. |
| itemName | string | required | max_length 1000 | `ItemSalesRow.itemName` of the latest business date of the range, and of the greatest outlet id when several outlets have that date. |
| quantity | integer, int64 | required | | Sum of `ItemSalesRow.quantity`. |
| itemsAmount | integer, int64 | required | | Sum of `ItemSalesRow.itemsAmount`. |
| discountAmount | integer, int64 | required | | Sum of `ItemSalesRow.discountAmount`. |
| passThroughAmount | integer, int64 | required | | Sum of `ItemSalesRow.passThroughAmount`. |
| costAmount | string, decimal | required, nullable | pattern `^-?[0-9]+(\.[0-9]{1,4})?$` | Sum of `ItemSalesRow.costAmount`. Null without `costs.view`. |
| grossProfitAmount | string, decimal | required, nullable | pattern as `costAmount` | Sum of `ItemSalesRow.grossProfitAmount`. Null without `costs.view`. |
| uncostedAmount | integer, int64 | required, nullable | | Sum of `ItemSalesRow.uncostedAmount`. Null without `costs.view`. |

### ReportKind

Enum for the export path. `sales_summary`: the sales summary report. `item_sales`: the item sales report. `sales_refunds`: every line of every sale and every refund of the range, one row each. It has no JSON report. Settled by the session on 21 December 2026 (LUM-73).

### SalesRefundsRow

The row of the `sales_refunds` export, a CSV record and not a JSON object. Settled by the session on 21 December 2026 (LUM-73): there is no JSON report for it, so there is no schema in the OpenAPI document. A row is a line of a sale or a line of a refund. The columns are in this order.

| Column | Type in the file | Sale row | Refund row |
|---|---|---|---|
| businessDate | date | `businessDate` of the sale | `businessDate` of the refund, which is the day it was made, whatever the date of its sale (C2) |
| outletId | uuid | outlet of the sale | outlet of the refund, which is the outlet of its sale |
| outletName | text | name the outlet has now | the same |
| occurredAt | date-time, UTC, milliseconds, `Z` | `soldAt`, the clock of the till | `createdAt`, the clock of the server, or of the till for a pushed refund |
| rowType | text | `sale_line` | `refund_line` |
| saleId | uuid | the sale | the sale that was refunded |
| refundId | uuid | empty | the refund |
| receiptNumber | text | of the sale | of the sale refunded |
| orderNumber | text | of the sale | of the sale refunded |
| saleLineId | uuid | the sale line | the sale line refunded |
| itemId | uuid | item of the sale line | the same |
| itemName | text | name on the sale line | the same |
| quantity | integer | units sold, as stored | units refunded, at least 1 |
| itemsAmount | integer, rupiah | the line amount before discounts | empty |
| discountAmount | integer, rupiah | the line amount minus its net amount, order discounts included, as the item sales do | empty |
| amount | integer, rupiah | the total of the line, with PBJT | the rupiah paid back for the line, never negative |
| isTaxInclusive | `true` or `false` | the price setting of the sale | the price setting of the sale refunded |
| taxRatePercent | decimal text, no trailing zero | PBJT rate of the line, such as `10` or `10.5`, empty when the line carried no tax | the same |
| reason | text | empty | the reason of the refund |
| stockAction | text | empty | `return_to_stock` or `waste` |
| isPassThrough | `true` or `false` | whether the shop only hands the money of the line on | the same |

Settled by the session on 21 December 2026 (LUM-73), the rules of the columns:

- `isTaxInclusive` comes from the sale, because the sale line does not hold it.
- Every number is written as stored. A refund row is never negative, and `rowType` says that the money went back. A sale row of a flagged sale can be 0 or negative in `quantity`, `itemsAmount`, `discountAmount` or `amount`, as the till sent it, with the same wording as `ItemSalesRow`. The file is the record of what is stored, so no row is turned positive.
- There is no cost, staff, tender, flag, note, per-line tax amount or refund tax column. The tax of a refund is in `refundTaxAmount` of the sales summary, and the free text of a refund note stays out.
- The rows are in the order `businessDate`, `outletId`, `occurredAt`, then sale rows before refund rows of the same instant, then `saleId` for a sale row or `refundId` for a refund row, then `saleLineId`. That key is unique, which a key of the sale id, the row type and the line is not: two refunds of one line at one instant tie on it. The order puts the outlet before the time, as the other two files do, and it is the order of the indexes, so a file is read by range scans.

### OwnerDashboardOutlet

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| outletId | string, uuid | required | | Outlet. |
| outletName | string | required | min_length 1 | Outlet name, so the app needs no second call. |
| businessDate | string, date | required | | Current business date of this outlet. Outlets in other zones can differ. |
| totals | SalesTotals | required | | Totals so far for that date. |

### OwnerDashboard

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| outlets | OwnerDashboardOutlet[] | required | sorted by outletName | The outlets the caller may see. |
| allOutlets | SalesTotals | required | | Sum of `outlets`. Proposal (C21): each outlet contributes its own current business date, so outlets on different dates are summed as they are. |
| generatedAt | string, date-time | required | | When the server built this body, by the clock of the database. |

### OwnerDashboardEventName

Enum of SSE event names. `dashboard`: data is an `OwnerDashboard`, always the whole body, so the app never merges deltas. `closing`: data is a `DashboardStreamClosing`, sent just before the server ends the stream.

### DashboardStreamClosing

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| reason | string, enum | required | `token_expired` | `token_expired`: the access token ran out. The app refreshes it and reconnects. |

SSE frame: `event:` is an `OwnerDashboardEventName`, `id:` is an opaque string, `data:` is the bare JSON of the schema without the envelope. Proposal (C74).

### PushTokenRequest

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| token | string | required | min_length 1, max_length 4096 (Proposal C54), pattern `^[!-~]{1,4096}$` | The FCM registration token of this app install. Settled by the session on 21 December 2026 (LUM-67): printable ASCII with no space, which is what FCM gives. |

### PushTokenRegistration

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| registeredAt | string, date-time | required | | When the server stored the token. |

### PushAlertType

Enum of the push alert types. The push data message carries only `type` (team item 24); the app loads the data after a tap. `shift_closed`: a shift was closed on a device. `low_stock`: an item's on-hand quantity is at or below its low-stock threshold. An item without a threshold sends no alert. `device_silent`: a device has had no contact for 24 hours. Proposal (24, C78). Documented in the description of `registerPushToken`, and listed in `components.schemas` as `PushAlertPayload` (one field, `type`, required). Proposal (C41): no alert inbox. A tap opens the existing shift, stock or device screen.

### BrowserErrorReport

No page contents, no form values, no session identifiers (`research/client-needs.md`).

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| message | string | required | min_length 1, max_length 1000 (Proposal C54) | Error text. May hold line breaks. |
| stack | string | nullable | max_length 8000 (Proposal C54) | Stack trace with file paths and line numbers. |
| pagePath | string | required | min_length 1, max_length 1000, starts with `/`, no `?`, no `#`, no control character | Path of the page where it happened. A path with a query or a fragment is refused, not cut. |
| appVersion | string | required | min_length 1, max_length 64, no control character | Version of the web app build. |
| occurredAt | string, date-time | required | RFC 3339 instant in UTC, ending in `Z`, with an optional fraction of 1 to 9 digits | Browser clock. The server also logs its own receive time. |

Settled by the session on 21 December 2026 (LUM-68): lengths count Unicode characters, as a JSON Schema `maxLength` does, not bytes and not UTF-16 units, so a client that cuts by `String.length` always passes. `occurredAt` is checked for its shape only, as the sync times are, so a date that does not exist, such as month 13, passes and is only logged. A field the schema does not name is ignored and never logged. Each failed rule answers 400 `E-100005` with the field in `field`.

### CashSummaryRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| reason | CashMovementReason | required, nullable | | Reason of the records. Null for records without a reason. |
| payInCount | integer, int32 | required | minimum 0 | Records of cash put in. |
| payInAmount | integer, int64 | required | | Rupiah put in. |
| payOutCount | integer, int32 | required | minimum 0 | Records of cash taken out. |
| payOutAmount | integer, int64 | required | | Rupiah taken out. |
| netAmount | integer, int64 | required | | `payInAmount` minus `payOutAmount`. |

### CashSummaryReport

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDateFrom | string, date | required | | First business date asked. |
| businessDateTo | string, date | required | | Last business date asked, inclusive. |
| rows | CashSummaryRow[] | required | in the order of `CashMovementReason`, null last | One row per reason that has a record. |
| dataAsOf | string, date-time | required | | The time taken just before the snapshot of the read. Records on a till that has not synced are not in the rows. |

### CashMovementReportRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date of the shift of the record. |
| outletId | string, uuid | required | | Outlet of the shift. |
| movement | CashMovement | required | | The record, as in the shifts area. |

### ProfitTotals

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| netSalesExcludingTaxAmount | integer, int64 | required | | Rupiah, sales less refunds, without PBJT and without money that only passes through. |
| costAmount | string, decimal | required | pattern `^-?[0-9]+(\.[0-9]{1,4})?$` | Rupiah, as `SalesTotals.costAmount`. |
| uncostedAmount | integer, int64 | required | | Rupiah of the sales whose cost is unknown. It is in no profit figure. |
| grossProfitAmount | string, decimal | required | pattern as `costAmount` | `netSalesExcludingTaxAmount` minus `uncostedAmount` minus `costAmount`. |
| drawerExpenseAmount | integer, int64 | required | | Rupiah, pay-outs less pay-ins with the reason `expense`. |
| enteredExpenseAmount | integer, int64 | required | minimum 0 | Rupiah of the costs entered with `createExpense`. |
| netProfitAmount | string, decimal | required | pattern as `costAmount` | `grossProfitAmount` minus `drawerExpenseAmount` minus `enteredExpenseAmount`. Below 0 is a loss. |

### ProfitRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date. |
| totals | ProfitTotals | required | | Totals of that date, all outlets added up. |

### ProfitReport

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDateFrom | string, date | required | | First business date asked. |
| businessDateTo | string, date | required | | Last business date asked, inclusive. |
| rows | ProfitRow[] | required | sorted by businessDate | One row per date that has a sale, a refund or a cost. |
| grandTotals | ProfitTotals | required | | Sum of the rows. |
| dataAsOf | string, date-time | required | | As in `CashSummaryReport`. |

## Operations

Every operation is read as described in conventions.md: "Envelope, errors and request id", "Shared failures", "Outlet scope", "Read-only tenant" and "Caching". Operations list only their own failures. Two operations are not envelope responses: `streamOwnerDashboard` (SSE frames) and `exportReport` (a CSV file). Proposal (C74, C73): this is an exception to `.claude/rules/openapi.md`, "Operations", which named `GET /openapi.json` as the only one. Settled by the session on 21 December 2026 (LUM-65): the 200 of `exportReport` is built and is the second exception, named in `.claude/rules/openapi.md`, `README.md` and the description of the API. Its 4xx and 5xx are still `ErrorBody`.

The report and dashboard operations read only. In a read-only tenant they still work (Fixed 10 December 2026; Proposal C1: the owner dashboard and push alerts stay as reads). The two push token operations are writes and follow the allow-list in conventions.md, "Read-only tenant". Tags: `reports` for the seven report operations, `owner-dashboard` for the dashboard pair, `push-tokens` for the token pair, `client-reports` for `createBrowserError`, `expenses` for the three expense operations, of which `createExpense` and `deleteExpense` are refused in a read-only tenant.

A till reads five of the reports for its staff member, for its own outlet only: `getSalesSummaryReport`, `listItemSalesReport`, `listItemSalesTotals`, `getCashSummaryReport` and `listCashMovementReport` (`conventions.md`, "Credentials and permissions"). `getProfitReport`, `exportReport` and the expenses stay in the back office. Settled by the session on 25 December 2026 (LUM-297).

Proposal (C56): a report or export call covers at most 93 days, and one report query runs under a `statement_timeout` of 10 seconds. Proposal (Q4b): data is kept 12 months after read-only starts, then the whole tenant is deleted. A report has no earliest date.

### getSalesSummaryReport

- Method and path: `GET /reports/sales-summary`
- Caller: web back office with the session cookie, and a till for its staff member. A bearer token answers 401, settled by the session on 21 December 2026 (LUM-65).
- Permission: `reports.view`. Proposal (C50, O1.REP): the exact string and which templates hold it follow the roles PRD (LUM-A-32). Settled by the session on 21 December 2026 (LUM-65): the Owner and Manager templates hold it and the Cashier does not.
- Request: query `businessDateFrom` (date, required), `businessDateTo` (date, required), `outletId` (uuid, optional). No `outletId` means every outlet in the caller's outlet scope, an archived one included.
- Response: 200, `result` is `SalesSummaryReport`. No paging: the range is bounded.
- Errors:
  - 400 `E-100008` (`invalid_query`): a date is missing, not written `YYYY-MM-DD` or a day that does not exist, or `outletId` is not a UUID.
  - 400 `E-600001`: `businessDateFrom` is later than `businessDateTo`. Field `businessDateFrom`.
  - 400 `E-600002`: range longer than 93 days, both ends counted. Proposal (C56). Field `businessDateTo`.
  - 403 `E-110011`: the caller lacks `reports.view`.
  - 403 `E-180002`: `outletId` is not an outlet the caller works in, an unknown one included.
- Rules:
  - Dates are business dates of each outlet. The server applies each outlet's cut-off and no client converts instants (item 21).
  - Reads rollup tables, never raw sales (`research/backend-architecture.md`). The current open business date is included (C57). Settled by the session on 21 December 2026 (LUM-65).
  - The checks run in this order: permission, the shape of the query, the range codes, the outlet.
  - Settled by the session on 21 December 2026 (LUM-65) (C2): a sale counts on its own business date and a refund on the date it was made (see "SalesTotals"). The summary and `getDayCloseReport` count by different dates, so their figures differ in six cases: a sale made on a shift that opened on another business date (the day close counts it on the date of the shift), a refund that names a shift that opened on an earlier business date than the refund, a sale or a refund of a shift the server does not hold (the day close leaves it out), a sale flagged `totals_mismatch` (the day close adds the payments and the summary adds the amount of the sale), the money that only passes through, which the tender totals hold, and a refund whose sale, line, tender or staff member the server does not know (LUM-140). The cash of that refund is in `cashRefunds` of the shift, which is flagged `unknown_reference`, and it is in no other total. A refund by another tender is in no total at all. The till sends it again once a day, and both are right once the server can store it. The description of the operation names the six cases.
  - A date in the future is allowed and finds no rows.
  - It works when the tenant is `read_only`, and it runs under the statement limit of `report_tx` (C56): a statement that takes longer than 10 seconds answers 503 `E-100004`.
- Status: Proposal. Date rules are the working default of item 21.

### listItemSalesReport

- Method and path: `GET /reports/item-sales`
- Caller: web back office, a till for its staff member.
- Permission: as `getSalesSummaryReport`.
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above; `sort` (enum `businessDate`, `-businessDate`, `quantity`, `-quantity`, `itemsAmount`, `-itemsAmount`, `passThroughAmount`, `-passThroughAmount`; default `-itemsAmount`); `page` and `pageSize`.
- Response: 200, `result` is `ItemSalesRow[]`, with `meta.page`, `meta.pageSize` and `meta.total`. Offset paging with total, because the range bounds the list (conventions.md, "Paging and sorting").
- Errors: as `getSalesSummaryReport`, plus `invalid_query` for an unknown `sort` value or a bad `page` or `pageSize`.
- Rules: reads the per-product-per-day rollup. Ties sort by `businessDate`, `outletId`, `itemId` so paging is stable. Settled by the session on 21 December 2026 (LUM-65): the sort key comes first and the three tie keys follow in ascending order, whatever the direction of the sort. A sale line that names an item the catalogue does not hold is counted under its id.
  - Settled by the session on 23 December 2026 (LUM-141): `quantity`, `itemsAmount` and `discountAmount` are before refunds. `passThroughAmount`, `costAmount`, `grossProfitAmount` and `uncostedAmount` are after refunds, on the date of the refund, so the lines add up to the day. A date on which an item was only refunded has a line with a `quantity` of 0, under the name on the sale refunded. `sort` takes no cost or profit field, so no order gives a profit away.
- Status: Proposal.

### listItemSalesTotals

- Method and path: `GET /reports/item-sales/totals`
- Caller: web back office, a till for its staff member.
- Permission: as `getSalesSummaryReport`.
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above; `sort` (enum `quantity`, `-quantity`, `itemsAmount`, `-itemsAmount`, `passThroughAmount`, `-passThroughAmount`; default `-itemsAmount`); `page` and `pageSize`.
- Response: 200, `result` is `ItemSalesTotal[]`, with `meta.page`, `meta.pageSize` and `meta.total`, which counts items.
- Errors: as `listItemSalesReport`.
- Rules: one line for each item of `listItemSalesReport` for the same query, with its figures added up. Ties sort by `itemId`. It is a route of its own, because `ItemSalesRow` requires `businessDate` and `outletId`. It is not in `exportReport`.
- Status: Settled by the session on 24 December 2026 (LUM-165).

### exportReport

- Method and path: `GET /reports/{report}/export`. The path ends in an action segment. Proposal (C85): allowed.
- Caller: web back office.
- Permission: `reports.export`. Proposal (C50, O1.REP): it may be held by the same templates as `reports.view`.
- Request: path `report` (`ReportKind`); query `businessDateFrom`, `businessDateTo`, `outletId` as above.
- Response: 200, a CSV file in UTF-8. Proposal (C35: CSV, UTF-8; C73: a direct download within the 93-day range cap, with no job, link or file storage). The response is not an envelope (see the exception above). The numbers equal the matching report for the same query, and money in the file is whole rupiah, except `costAmount` and `grossProfitAmount`, which have up to 4 decimals. For `sales_refunds` there is no matching report, and its sums are in the rules below.
- Errors: `E-600001` and `E-600002` as above, `invalid_query` for a `report` that is not listed or a bad query, 403 `E-110011` without `reports.export`, 403 `E-180002` for an outlet outside the caller's outlets, and 503 `E-600003` when the one export slot is taken and does not come free in 30 seconds (`Retry-After` tells when to try again). They and any failure before the file begins are an `ErrorBody`.
- Rules: `Content-Disposition` names a file with the report, the dates and the outlet. The size limit is the range cap.
  - Settled by the session on 21 December 2026 (LUM-65), the file: UTF-8 with a byte order mark, so Excel on Windows reads non-ASCII names right. On a PC whose list separator is a semicolon, as with the Indonesian region, a double-click puts each row in one cell, so the client tells the user to open the file with Data, From Text/CSV. Commas between cells, and a CRLF after every record, the last one included (RFC 4180). The first record holds the camelCase names of the columns. A cell that holds a comma, a double quote, a carriage return or a line feed is quoted and its quotes are doubled. A text cell (`itemName`, `outletName`, and in `sales_refunds` also `receiptNumber` and `orderNumber`) that starts with `=`, `+`, `-`, `@`, a tab or a carriage return gets a `'` in front and the whole cell is quoted (OWASP, "CSV injection"), so a spreadsheet never runs it as a formula. The same holds after every `;`, tab, carriage return and line feed inside the text, because a PC whose list separator is a semicolon starts a new cell there: the `'` goes right after that character, also when double quotes or spaces stand between it and the formula character. Settled by the session on 24 December 2026 (LUM-252). A name with such a place is changed by the quote. A number cell is written from the number and never changed, so `-5000` and `-700.5` stay numbers.
  - Columns of `sales_summary`: `businessDate`, `outletId`, `outletName`, `salesCount`, `itemsAmount`, `discountAmount`, `taxAmount`, `totalAmount`, `salesExcludingTaxAmount`, `refundAmount`, `refundTaxAmount`, `passThroughAmount`, `costAmount`, `grossProfitAmount`, `uncostedAmount`. Columns of `item_sales`: `businessDate`, `outletId`, `outletName`, `itemId`, `itemName`, `quantity`, `itemsAmount`, `discountAmount`, `passThroughAmount`, `costAmount`, `grossProfitAmount`, `uncostedAmount`. Without `costs.view` the cells of the last three are empty and the header is the same. `outletName` is the one column beyond the JSON row, added because an owner cannot read a UUID, and it holds the name the outlet has now. There is no row for the sum. The rows of the two reports are in the order `businessDate`, `outletId`, `itemId`. Columns and order of `sales_refunds`: see `SalesRefundsRow`.
  - Settled by the session on 21 December 2026 (LUM-65), the headers: `Content-Type: text/csv; charset=utf-8` and `Content-Disposition: attachment; filename="<report>_<from>_<to>.csv"`, with `_<outletId>` before `.csv` when `outletId` is given. The name is ASCII, so no `filename*`.
  - Settled by the session on 21 December 2026 (LUM-65), the memory: the file is read from the rollup in chunks of 5,000 rows by key, each chunk in a transaction of its own, and each chunk is sent before the next is read, as a streaming body. The API stays near its measured memory whatever the range, and no database connection is held while a slow client downloads. The server makes one export at a time, so a second waits up to 30 seconds for the first and then answers 503 `E-600003` with `Retry-After` (block 60 holds the next serial after `E-600002`, and `E-600004` stays with the dashboard stream cap). A chunk waits at most 60 seconds for the client to take the ones before it, so a client that stops reading ends its own download and frees the slot. The body ends with an end marker. A chunk that fails after the 200 has begun, a client that stops reading and a task that stops for any other reason all close the body without the marker, which makes the body fail, so the client sees a broken download and never a short file that looks whole. The failure is logged. The rows are read chunk by chunk while sales keep arriving, so the rows can come from slightly different moments. A sale on a till that has not synced is missing, and it joins its own business date when it arrives. A row that is created behind the key of the download is missing from it, as in two report calls.
- `sales_refunds`, Settled by the session on 21 December 2026 (LUM-73) (C95): the list of every sale line and refund line of the range, with the columns and the order of `SalesRefundsRow`. The range limit, the scope of the outlets, the permission, the file format, the headers, the one export slot and the end marker are those of the other two reports, and so is the read-only tenant. Its rules:
  - It reads the sales and refunds themselves and not a rollup, so it is the one export that grows with the number of sales. A range of 93 days with 2,000 sales a day is about 560,000 rows, which are 112 chunks of 5,000 rows. A row is about 330 bytes, so a chunk is about 2 MB (assessment).
  - A chunk is one statement with a branch for the sale lines and a branch for the refund lines. Each branch has its own order and its limit of one chunk, and the statement merges the two. The sale branch reads the new index in that order and stops at its limit. The refund branch is small enough to read and sort every refund of the range after the key, so it does not need its index. The key of the next chunk is made of the values of the last row as the database holds them, with their microseconds, and never of the text in the file, which has milliseconds, so rows of one millisecond are never skipped or repeated.
  - Measured as the app role under row-level security on 186,000 sales with 558,000 lines in two outlets over 93 days and 3,700 refunds, PostgreSQL 18.7 on a development machine: the first chunk took 70 ms and a chunk in the middle 55 ms. The sale branch is an index scan with a limit on the new index. The comparison of the whole key holds a column of the sale line, which no index has, so the statement also compares the first three values of the key, which are on the sale or the refund, and that is the part the index uses. The refund branch reads every refund of the range after the key, joined and sorted, about 25 ms for 3,700 refunds, so a file costs about 7 seconds (assessment, 112 chunks, not measured on the VM). Refunds are rare, so that stays small.
  - A refund is in the range by its own business date. The branch of the refunds never looks at the date of the sale, so a refund of a sale before the range is in the file and a refund of a sale in the range, made after it, is not.
  - For the same query the `quantity`, `itemsAmount` and `discountAmount` of the sale rows with `isPassThrough` `false` add up to the lines of the item sales report. `refundAmount` of the sales summary is the `amount` of the refund rows without those with `isPassThrough` `true` and `return_to_stock`. `passThroughAmount` is the `amount` of the sale rows with `isPassThrough` `true`, less those refund rows. A pushed refund that paid back more than `createRefund` gives for the units that were left counts there only up to that amount, and the rest is in `refundAmount` (LUM-140). The sale rows add up to the sales summary only for sales whose lines add up to their totals, because a `totals_mismatch` sale carries totals of its own that its lines may not reach.
  - Indexes, added by this issue: `sale (tenant, businessDate, outlet, soldAt, id)` and `refund (tenant, businessDate, outlet, createdAt, id)`. A refund had no index on its business date. The index of the sales that has the outlet before the date stays for `listSales`.
  - A sale with `clock_out_of_range` shows the time of its till in `occurredAt`, which can be far from the time the server received it. Its row is still on its own business date.
  - A refund has the outlet of its sale because the code that makes it copies it, and the database does not enforce it. A refund path that comes later must keep it, because the list filters refunds by the outlet of the refund.
  - A spreadsheet with Indonesian regional settings can read `10.5` in `taxRatePercent` as text. The contract writes a rate with a dot everywhere. The same holds for `costAmount` and `grossProfitAmount` in the other two files. There the dot separates thousands, so `2876.9231` can also become a number 10,000 times too large. The client tells the user to import the file with a locale that writes decimals with a dot, such as English. Not tried in Excel (LUM-141).
- Status: Proposal.

### getCashSummaryReport

- Method and path: `GET /reports/cash-summary`
- Caller: web back office, a till for its staff member.
- Permission: as `getSalesSummaryReport`.
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above.
- Response: 200, `result` is `CashSummaryReport`.
- Errors: as `getSalesSummaryReport`.
- Rules, Settled by the session on 23 December 2026 (LUM-137):
  - A cash record counts on the business date and at the outlet of its shift, as in the day close, so the pay-ins and pay-outs of all reasons add up to `payIns` and `payOuts` of the same days.
  - Cash refunds are not here, because the sales reports hold the refunds.
  - A record of a shift the server does not hold is left out until the shift arrives, as in the day close.
  - Amounts are added as sent, a flagged amount below 1 included.
  - The net is shown because a record that was taken back leaves two opposite records.
  - It works when the tenant is `read_only`, and it does not need `costs.view`, because holders of `shifts.view` see the same records already. It runs under the statement limit of `report_tx` (C56). It reads the records themselves, with no rollup.

### listCashMovementReport

- Method and path: `GET /reports/cash-movements`
- Caller: web back office, a till for its staff member.
- Permission: as `getSalesSummaryReport`.
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above; `reason` (`CashMovementReason`, optional); `sort` (enum `createdAt`, `-createdAt`; default `-createdAt`); `page` and `pageSize`.
- Response: 200, `result` is `CashMovementReportRow[]`, with `meta.page`, `meta.pageSize` and `meta.total`.
- Errors: as `getSalesSummaryReport`, plus `invalid_query` for an unknown `reason` or `sort` value or a bad `page` or `pageSize`.
- Rules, Settled by the session on 23 December 2026 (LUM-137): the records and their dates are those of `getCashSummaryReport`. Ties sort by `id` ascending, whatever the direction of the sort. There is no CSV of the cash records.

### getProfitReport

- Method and path: `GET /reports/profit`
- Caller: web back office.
- Permission: `reports.view`, `costs.view` and `expenses.manage`. Without `costs.view` every profit figure would be null, so the report is refused. `expenses.manage` is needed because the report shows the entered costs, wages included. Settled by the session on 23 December 2026 (LUM-155).
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above.
- Response: 200, `result` is `ProfitReport`.
- Errors: as `getSalesSummaryReport`.
- Rules, settled by the session on 23 December 2026 (LUM-142):
  - What counts, and on which date and outlet, is in "Net profit".
  - The two reads run in one snapshot. The costs have no rollup, because there are a few a day and one can be entered or deleted for a past date.
  - It works when the tenant is `read_only`. It runs under the statement limit of `report_tx` (C56). There is no CSV of it.
  - The owner dashboard shows the gross profit only, because a cash record and an entered cost do not wake its stream.

### getOwnerDashboard

- Method and path: `GET /owner-dashboard`
- Caller: owner app, bearer access token (sign-in is the auth area).
- Permission: `reports.view`. Proposal (C9): any back-office account may sign in to the owner app, and each screen needs its own permission.
- Request: no parameters. It shows each outlet's current business date.
- Response: 200, `result` is `OwnerDashboard`. No paging: the outlets of a tenant are few.
- Errors: none of its own.
- Rules:
  - The first load for a client that does not open the stream.
  - Limits outlets to the caller's scope.
  - Reads the rollup row of the current business date (C57), never raw sales.
  - An outlet with no sale on its current date shows zeros. Settled by the session on 21 December 2026 (LUM-66): an archived outlet is listed only while it has a rollup row on its current business date, so a day that was sold in still adds up and a closed shop leaves the list.
  - Settled by the session on 21 December 2026 (LUM-66): the caller must hold an app access token. A cookie session, alone or next to a token, answers 401 `E-110006` before any lookup, as for the stream.
  - If item 15 falls back to polling with ETag, this route would carry the ETag. Not drafted.
- Status: Proposal.

### streamOwnerDashboard

- Method and path: `GET /owner-dashboard/events`
- Caller: owner app only. Not the web back office (team item 27, working default A: bearer token only, no cookie session).
- Permission: bearer access token. Same permission as `getOwnerDashboard`.
- Request: header `Last-Event-ID` (optional, string). No query parameters. Proposal (C74): the server ignores it, because there is no replay.
- Response: 200 `text/event-stream`. Events are `OwnerDashboardEventName`. The stream opens with a full `dashboard` event after every connect and reconnect. A `dashboard` event follows when the rollup row of the current business date is refreshed, not once per ingested sale. The server sends keep-alive comments every 15 seconds. Proposal (15): a starting value to measure on the VM.
- Errors:
  - 503 `E-600004`: a cap on open streams is reached. Sends `Retry-After`. Proposal (15): 50 open streams, a starting value to measure on the VM. Of those, one tenant holds at most 10 and one sign-in of the owner app at most 5, so no one of them takes every place, and each of the three limits gives the same answer. Settled by the session on 24 December 2026 (LUM-252). Settled by the session on 21 December 2026 (LUM-66): `Retry-After` is 30 seconds, as for `E-600003`, and the body has no `meta.retryAfterSeconds`. A place is held from the answer to the end of the stream, and a refused request holds none.
  - 401: the token is expired at connect time.
- Rules:
  - Only one-way data, read only (Q12).
  - Closes cleanly when the access token expires: sends `closing` with `token_expired`, then ends the stream. Settled by the session on 21 December 2026 (LUM-66): the time left is read from the clock of the database with the first body, so a skewed server clock does not move it.
  - The request timeout layer must not cut this route (`stack.md`, layers 1 and 4).
  - Tenant filtering is done in application code, because the fan-out bypasses RLS, so a cross-tenant test is required (`stack.md`, layer 10).
  - Settled by the session on 21 December 2026 (LUM-66): the notice carries only the tenant id and is sent when the sale or refund that changed the rollup commits. A sale the server refuses, quarantines or defers writes no rollup row and sends nothing. A duplicate sends nothing.
  - Settled by the session on 21 December 2026 (LUM-66): events of one stream are throttled, not debounced. The first change opens a window of one second and one read at its end covers every change in it. Later changes do not extend the window, so a continuous load gives one read per second and never starves the app.
  - Settled by the session on 21 December 2026 (LUM-66): every read of a stream is a new snapshot of the database, so a body is never built from two moments. A body shows the business date and the outlet name as they were when it was read, so a rename or a cut-off change shows after the next event or after a reconnect.
  - Settled by the session on 21 December 2026 (LUM-66): the first stream of a process starts the listener and waits until it listens before it reads, so no change can fall between the read and the listen. If the listener connection drops, the service connects again every second, and when it is back every open stream reads again and sends a `dashboard` event, because a notice may have been lost.
  - Settled by the session on 21 December 2026 (LUM-66): the stream ends with no `closing` event when the server shuts down, when a read fails, or when a client that stopped reading has filled its buffers. A stalled client can hold its place until its token expires. The app reconnects and gets the full body. A graceful shutdown does not wait for open streams.
  - Settled by the session on 21 December 2026 (LUM-66): the listener has its own connection, named `lumio-api-listen`, outside the pool of the requests, so streams never take a connection from the requests.
- Status: Working default (team item 15 for SSE with a hard cap, item 27 for bearer only). The event names and the frame shape are proposals (C74).

### registerPushToken

- Method and path: `PUT /push-tokens/current`
- Caller: owner app, after sign-in, at every start of the app while signed in, and whenever FCM gives a new token. Bearer access token.
- Request: body `PushTokenRequest`.
- Response: 200, `result` is `PushTokenRegistration`.
- Errors: `invalid_body`: the token is empty, too long, or holds a space, a control character or a character outside ASCII. Field `token`.
- Rules:
  - Idempotent. `current` means the caller's own owner-app sign-in session. Proposal (C64): one token per sign-in session, and the call replaces the stored one, so a changed FCM token needs no delete first. No per-outlet alert switch.
  - The FCM sender is a background job (team items 6 and 24). It sends a data message that holds only `PushAlertType`.
  - The residency check for FCM follows the Azure region (`../stack.md`, layer 15).
  - Settled by the session on 21 December 2026 (LUM-67): the route takes the app access token only. It needs no permission, answers in a read-only tenant, writes no audit entry and takes no CSRF token. A cookie session, alone or next to a token, answers 401 `E-110006`. A token that another session of the tenant holds moves to the caller, so a phone that signs in again keeps one registration.
  - Settled by the session on 21 December 2026 (LUM-67): who gets an alert. A person gets it only when they work in the outlet of the event (or in all outlets) and their role holds the permission of the screen the tap opens: `shifts.view` for `shift_closed`, `stock.view` for `low_stock`, `devices.view` for `device_silent`. The Owner role holds every permission. A deactivated staff member gets nothing, and the token is deleted.
  - Settled by the session on 21 December 2026 (LUM-67): what raises an alert. `shift_closed`: a till closes a shift that was open. A repeat close, the close of a shift the server never saw open, and `forceCloseShift` raise none. `low_stock`: a sale, receipt, adjustment, waste entry or count takes a stocked, active item of a live outlet from above its threshold to at or below it, detected once where the levels are written, so a sale that is quarantined raises none. Setting or raising a threshold raises none. `device_silent`: a device that is not revoked has had no contact for 24 hours, checked every 15 minutes. One alert for each silence, and the next one needs contact first.
  - Settled by the session on 21 December 2026 (LUM-67): delivery. Alerts are written in the transaction of the event and sent after it commits, by a job that runs every minute and sends at most 100 messages or 45 seconds a run, one after the other. Alerts of one kind for one token that wait together go out as one message, and the message sets `collapse_key` to the kind, so a phone shows one of them. The message has `android.priority` `HIGH` and a time to live of 24 hours. An alert still unsent after 24 hours is never sent and the hourly purge deletes it. FCM answers: a 404 `UNREGISTERED`, a 400 with the `errorCode` `INVALID_ARGUMENT` that names no wrong field or a 403 `SENDER_ID_MISMATCH` deletes the token, but only while the row still holds the token that FCM refused, because the app registers a new token when FCM rotates one and that keeps the row; any other 400 drops the message and keeps the token; 429, 5xx, a timeout and any other answer to a message (such as a 404 that is not `UNREGISTERED`) keep the rows and retry after 1 minute doubling to 1 hour, or the `Retry-After` when it is longer (never over 1 hour), and end the run, so one odd answer never blocks the messages behind it; a token exchange with no answer, 429 or 5xx keeps the rows and retries as for a message (settled by the session on 23 December 2026, LUM-123), any other failed token exchange, and a 401 or 403 with no `errorCode` (the key, its role or the API is at fault), end the run and change nothing, and the last two also drop the cached access token. Latency is a few minutes at most: the tick of the job is one minute, and a run can be held up by the jobs before it and last about a minute.
  - Settled by the session on 21 December 2026 (LUM-67): a token is dropped when its sign-in session ends (sign-out, a reused refresh token, a password change, a deactivation, an expired refresh token). The sender lists only messages of a live session, so a revoked session never gets an alert, and the hourly purge job (which runs also when push is off) deletes the token and its rows.
  - Settled by the session on 21 December 2026 (LUM-67): FCM is off when `LUMIO_FCM_SERVICE_ACCOUNT_FILE` is not set. The routes and the outbox work, nothing is sent, and the rows wait for up to 24 hours.
  - Settled by the session on 21 December 2026 (LUM-67): no staff-lock alert in release 1. A later option adds a fourth `PushAlertType` value.
- Status: Working default (team item 24, A). The route shape is a proposal (C64).

### deletePushToken

- Method and path: `DELETE /push-tokens/current`
- Caller: owner app, at sign-out. Bearer access token.
- Request: no parameters.
- Response: 200, `EmptySuccessBody`. Idempotent: deleting when none is stored also returns 200.
- Errors: none of its own.
- Rules: the server also drops the token when the session is revoked or the sign-in is deleted. Without this, a signed-out phone would still get alerts.
- Status: Proposal (C64).

### createBrowserError

- Method and path: `POST /browser-errors`
- Caller: web back office, including pages before sign-in.
- Permission: none, because errors happen on the sign-in page too. There is no session, so no CSRF token. Proposal (C75): the `Origin` check and Fetch Metadata of team item 23 apply as on every unsafe method, with a rate limit per IP (team item 4) and a small body limit of its own. Settled by the session on 21 December 2026 (LUM-68): the origin check is the layer that runs around every route, so a cross-site post gets 403 `E-110007` before the limits and the handler. The body limit is 64 KiB, and a body over it answers 413 `E-100006` with and without a `Content-Length`. The per-IP budget is 30 reports a minute in a fixed window, counted before the body is read, and the service as a whole takes 60 valid reports a minute, counted after the fields pass and before any database call. Over either, 429 `E-100007` with `Retry-After`. The service budget exists because this is the only anonymous route that turns each request into a log write, and per-IP budgets multiply with the addresses a sender has. Reports are best effort, so losing some in a flood is accepted.
- Request: body `BrowserErrorReport`. The client sends `Content-Type: application/json`. A `sendBeacon` call with a string sends `text/plain` and gets 400.
- Response: 200, `EmptySuccessBody`. The answer is the same whether a session was found or not.
- Errors: `invalid_body`: a field is missing, too long or breaks its rule. `payload_too_large`. `rate_limited`. The 403 of the origin check. No 401: a missing, malformed, unknown or expired cookie is an anonymous report. No 503: a lookup that fails is logged as a warning and the report is logged without a tenant.
- Rules:
  - Writes one JSON log line with the request id and the tenant id if a session exists. Personal fields are redacted (`stack.md`, layer 13). Proposal (11): error data goes to the own JSON logs, with no hosted service until a residency check.
  - Settled by the session on 21 December 2026 (LUM-68): the line is an `info` event with target `browser_error`, the fixed message `browser error reported` and the fields `error_message`, `stack` (absent when null), `page_path`, `app_version`, `occurred_at` and `tenant_id` (absent without a session). The report text goes in `error_message` and not in `message`, because the log-based alerts of `stack.md`, layer 13, match events by their message, and report text there would let anyone forge or hide an alert line. The level is `info` for the same reason. Values are logged as strings, which the JSON formatter escapes, so a line break in a report cannot start a second line. No header, cookie, token or client address is logged. The server receive time is the timestamp of the event. An operator can silence the events with `browser_error=off` in `RUST_LOG`, which needs a restart.
  - Settled by the session on 21 December 2026 (LUM-68): the tenant comes from the session cookie only. The `Authorization` header is ignored, because only the web back office sends reports. The lookup is a read of its own that writes nothing and does not move the idle limit of the session, so a page that reports errors in a loop cannot keep a session alive up to its 12-hour limit. No CSRF check: the route changes nothing and the origin layer has refused cross-site browsers. The lookup runs only when the cookie holds a well-formed token and the report passed every check and the service budget. A cookie without a live session, and a database that cannot be read, give the same 200.
  - Settled by the session on 21 December 2026 (LUM-68): redaction is hand-written and applies to `message`, `stack`, `pagePath` and `appVersion`. In order: DEL, the C1 controls (U+007F to U+009F) and the bidirectional controls (U+202A to U+202E, U+2066 to U+2069) become U+FFFD, because the JSON formatter escapes only the controls below U+0020 and a journal reader or a terminal acts on the rest. In every URL (a word with `://`, which runs to a space or one of ``"'<>(){}` ``) the user name and password before the last `@` of the address are dropped, and the query and the fragment are cut, keeping a trailing `:line` or `:line:column`. A word that starts with `/` is cut the same way, and any other word is cut at its `?` when a `/` comes before it. An email address is replaced by `[email]`, where an address has text before `@` (letters of any script count) and a domain with a dot whose last label has a letter, so `react@18.2.0` and `user@localhost` stay. A run of 32 or more ASCII hex digits that is a whole word is replaced by `[hex]`, which covers the 64-digit session, app, device, CSRF and reset tokens and leaves chunk hashes and UUIDs. Not redacted: JWTs, phone numbers, names, a query value with a space in it after the cut, and free-form values, so the web client sends none of them. Redaction is best effort.
  - Stores nothing in the database.
  - Not idempotent, and a repeat only adds a log line.
  - The route is open, so the subscription state does not apply. It works in a tenant in `read_only` and does not call `ensure_writable`.
- Status: Proposal (`lumio-web` O5).

## Expense

A cost of the shop that was not paid from the drawer, such as rent or wages sent by transfer, which a person with `expenses.manage` enters in the web back office. No accounts, debts or balances. Decided by the owner on 23 December 2026 (LUM-129). The rules below are settled by the session on 23 December 2026 (LUM-136).

- A cost paid from the drawer is a cash record with the reason `expense` and is not entered again.
- It counts in full on its `businessDate`. A rent for a year is not spread.
- `outletId` null means the whole business. It is never divided over the outlets.
- A wrong expense is deleted and entered again. A cost entered later changes the reports of its date, because no day is locked.
- PBJT paid to the region is not an expense, because sales are counted without it. Goods bought to sell are not an expense, because their cost counts when they are sold.

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| id | string, uuid | required | | Made by the client. |
| outletId | string, uuid | required, nullable | | Outlet of the cost. Null is the whole business. |
| businessDate | string, date | required | | The date the cost counts on. A past or a future one. |
| kind | ExpenseKind | required | | |
| amount | integer, int64 | required | 1 to 10000000000000 | Rupiah. |
| note | string | required, nullable | 1 to 200 characters | Needed for `other`. |
| createdAt | string, date-time | required | | When the cost was entered. |

`ExpenseKind`: `rent` rent of the shop, `wages` pay of the staff, `utilities` electricity, water and internet, `other` any other cost.

All three operations take the session cookie only, so a bearer token answers 401, and need `expenses.manage`. The Owner and Manager templates hold it and the Cashier template does not. A Manager role that existed before the permission does not get it, and the owner adds it in the web back office. The routes have the tag `expenses`.

### createExpense

- Method and path: `POST /expenses`, with the CSRF header.
- Request: `id`, `outletId`, `businessDate`, `kind`, `amount`, and `note`. `outletId` is a key that must be present and may be null, so a client that forgets it does not book a cost of the whole business. `note` may be absent or null.
- Response: 201, or 200 for a repeat of the same `id` with the same values. `result` is the expense.
- Errors:
  - 400 `E-100005`: a rule of the body is broken, on its field.
  - 403 `E-180002`: an outlet the caller does not work in, or a null `outletId` from a caller who does not work in all outlets. An archived outlet is accepted, because its last bill comes after it closed.
  - 403 `E-100010`: the tenant is `read_only`.
  - 409 `E-100009`: the `id` belongs to an expense with other values.
- Audit: `expense.create`, with `outletId`, `businessDate`, `kind`, `amount` and `note`.

### deleteExpense

- Method and path: `DELETE /expenses/{expenseId}`, with the CSRF header.
- Response: 200 with no data.
- Errors:
  - 400 `E-100008`: `expenseId` is not a UUID.
  - 404 `E-600005`: the expense is not found, so a repeat is too. One of another tenant, or outside the outlets the caller works in, is not found either.
  - 403 `E-100010`: the tenant is `read_only`.
- Audit: `expense.delete`, with the values of the cost.

### listExpenses

- Method and path: `GET /expenses`
- Request: query `businessDateFrom` and `businessDateTo` (date, optional, both included, no limit on the range), `outletId` (uuid, optional), `page`, `pageSize` (1 to 200, default 50), `sort` (`businessDate` or `-businessDate`, default `-businessDate`, then `id`).
- A caller who works in some outlets gets the expenses of those outlets and none of the whole business.
- Errors:
  - 400 `E-100008`: a bad date, `businessDateFrom` after `businessDateTo`, or another `sort`.
  - 403 `E-180002`: `outletId` is not an outlet the caller works in.
- It works when the tenant is `read_only`.

## Open questions

The questions of this area, with their proposed answers, are in [questions.md](questions.md). This table maps this file's ids to its rows.

| Id in this file | Row in questions.md |
|---|---|
| O1 | O1.REP |
| Q21 | Q21 |
| Q4b | Q4b |
| Item 20 | 20 |
| Item 15 | 15 |
| Item 24 | 24, C78 |
| `lumio-web` O5 | `lumio-web` O5 |
| Item 11 | 11 |
| R1 | O1.REP |
| R2 | C56 |
| R3 | C35 |
| R4 | C73 |
| R5 | C57 |
| R6 | C21 |
| R7 | C9 |
| R8, R16 | C74 |
| R9, billing question on writes by a read-only tenant | C1 |
| R10 | C54 |
| R11 | C75 |
| R12 | C64 |
| R13 | C15 |
| R14 | C2 |
| R15 | C41 |
| R17 | C95 |
| R18 | C85 |
| FCM residency (item 24, O10) | O10, and `../stack.md`, layer 15 |
| `lumio-desktop` O14, O11 and the Android notes | "Client repos" and "Not release 1" |
