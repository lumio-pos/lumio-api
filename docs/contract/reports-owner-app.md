# Reports, owner app and client delivery contract draft

Draft for the owner to review. No code. Paths use the `/api` prefix of team item 22 (working default, the owner still decides the prefix with `lumio-web` O3). Proposed error block for this area: `60`, so codes read `E-60nnnn`. The orchestrator settles block numbers.

## Scope

- Report endpoints of the web back office: take plain business dates and an optional outlet, apply the outlet cut-off on the server, return a business date per row. Basis: team item 21 (working default). Which reports exist and which fields they carry is a proposal (O1, Q21).
- Report export. Basis: Fixed 10 December 2026 ("reports and export stay available" to a lapsed, read-only tenant). The file format and the transport are open (new questions R3, R4). Export of sales and refunds is a gap: an open question only (R17), no operation is drafted.
- Rollups: no endpoint. Daily rollup jobs per tenant, outlet and business date (team item 6, `research/client-needs.md`, "Rollups, day close and stale devices") feed the reports. The contract shows them only as `dataAsOf` on report and dashboard bodies. Daily rollups cannot give today's live totals, so the dashboard needs an intraday source. Which source waits on R5. Basis: proposal.
- Owner dashboard for the read-only owner phone app (Fixed, 10 December 2026: the owner phone app is read-only at launch): totals per outlet and for all outlets, as a snapshot and as a live stream. The stream is SSE with a semaphore cap, bearer token only (team items 15 and 27, working defaults). The snapshot is a proposal.
- Push alerts: token registration endpoints for the owner app (team item 24, working default A). The sender is a background job, not an endpoint. Three alerts: shift closed, low stock, device silent too long. Basis: team item 24.
- Browser error endpoint: conditional. The docs say it is needed only if `lumio-web` O5 picks this route. Drafted so the owner can see its shape. Basis: proposal, waits on `lumio-web` O5 and team item 11.
- Not drafted, because the docs do not say release 1 needs an endpoint: crash report ingest (only if a client uses ACRA or sends dumps, `lumio-desktop` O14 for the desktop), APK hosting (only if the Android apps update outside Google Play, not stated), installer and update manifest (desktop cashier, after release 1, `lumio-desktop` O11). Certificate pinning needs no endpoint, only a rotation plan with the clients and the reverse proxy (team item 13).
- Out of this area: till close and shift reports, listing single sales, stock endpoints, owner app sign-in and tokens, billing.

## Resources

Conventions used below. Money is a whole-rupiah JSON integer with `format: int64` (team item 18). Quantities are decimal strings. A business date is a string with `format: date` (`YYYY-MM-DD`). An instant is a string with `format: date-time` carrying its offset. All ids are `format: uuid`. Field names are camelCase. Enum values are snake_case. Date filters are `businessDateFrom` and `businessDateTo`.

### SalesTotals

Sales totals of a group of orders. Field set is a proposal and waits on Q21 (bill calculation order) and on the refund first slice.

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| salesCount | integer, int32 | required | minimum 0 | Paid orders counted. |
| itemsAmount | integer, int64 | required | | Rupiah, before discounts, at the item prices as entered. For taxed lines it contains PBJT in a sale whose `isTaxInclusive` is true and excludes it when false. Lines of untaxed items hold no PBJT in either mode. For sales without PBJT use `salesExcludingTaxAmount`. |
| discountAmount | integer, int64 | required | minimum 0 | Rupiah, all discounts on these orders, on the same price basis as `itemsAmount`. |
| taxAmount | integer, int64 | required | minimum 0 | Rupiah of PBJT charged, on taxed lines only. A line of an item with `isTaxed` false (null `taxRatePercent`, sync area) adds 0. The same meaning in both price modes. |
| totalAmount | integer, int64 | required | | Rupiah the customers paid for these orders, with PBJT, in both price modes. Gross: refunds are not taken off. |
| salesExcludingTaxAmount | integer, int64 | required | | `totalAmount` minus `taxAmount`: sales without PBJT, the same meaning in both price modes. Proposal. |
| refundAmount | integer, int64 | required | minimum 0 | Rupiah paid back in refunds whose own business date falls in the group (C2). Proposal. |
| refundTaxAmount | integer, int64 | required | minimum 0 | Rupiah of PBJT inside `refundAmount`, from taxed lines only. Proposal. |

One tenant switch decides whether item prices include PBJT (owner decision of 18 December 2026, selling settings). A report reads the mode stored on each sale (`isTaxInclusive`, sync area), never the current switch, so a range that spans a change of the switch is still right in `taxAmount`, `totalAmount` and `salesExcludingTaxAmount`. Only `itemsAmount` and `discountAmount` then mix two price bases.

A report shows gross (`totalAmount`), refunds (`refundAmount`) and net, which is `totalAmount` minus `refundAmount`.

### SalesSummaryRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date of the outlet, from its cut-off. |
| outletId | string, uuid | required | | Outlet of the row. |
| totals | SalesTotals | required | | Totals for that outlet and date. |

### SalesSummaryReport

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDateFrom | string, date | required | | First business date asked. |
| businessDateTo | string, date | required | | Last business date asked, inclusive. |
| rows | SalesSummaryRow[] | required | sorted by businessDate, then outletId | One row per outlet and business date that has orders. A date without orders has no row. |
| grandTotals | SalesTotals | required | | Sum of all rows. |
| dataAsOf | string, date-time | required | | When the rollups behind the rows last ran. Sales still on an offline device are not in the rows. |

### ItemSalesRow

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| businessDate | string, date | required | | Business date of the outlet. |
| outletId | string, uuid | required | | Outlet of the row. |
| itemId | string, uuid | required | | Catalogue item. |
| itemName | string | required | min_length 1 | Name as printed on the sale lines (snapshot), so a renamed item keeps its old name on old days. |
| quantity | string (decimal) | required | | Units sold. A decimal string because weight items have fractions (team item 18). |
| itemsAmount | integer, int64 | required | | Rupiah, before discounts, at the item prices as entered (as `SalesTotals.itemsAmount`). |
| discountAmount | integer, int64 | required | minimum 0 | Rupiah, on the same price basis. |

The list response is `ItemSalesRow[]` in `result`. The paging fields in `meta` are `page`, `pageSize` and `total`, a team point inside item 20.

### ReportKind

Enum for the export path. `sales_summary`: the sales summary report. `item_sales`: the item sales report.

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
| allOutlets | SalesTotals | required | | Sum of `outlets`. What it sums when outlets sit on different business dates waits on R6. |
| generatedAt | string, date-time | required | | When the server built this body. |

### OwnerDashboardEventName

Enum of SSE event names. `dashboard`: data is an `OwnerDashboard`, always the whole body, so the app never merges deltas. `closing`: data is a `DashboardStreamClosing`, sent just before the server ends the stream.

### DashboardStreamClosing

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| reason | string, enum | required | `token_expired` | `token_expired`: the access token ran out. The app refreshes it and reconnects. |

SSE frame: `event:` is an `OwnerDashboardEventName`, `id:` is an opaque string, `data:` is the JSON of the schema without the envelope. The stream is an exception to the envelope rule (R16). Whether frames carry the envelope waits on R8.

### PushTokenRequest

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| token | string | required | min_length 1, max length open (R10) | The FCM registration token of this app install. |

### PushTokenRegistration

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| registeredAt | string, date-time | required | | When the server stored the token. |

### PushAlertType

Enum of the push alert types. The push data message carries only `type` (team item 24); the app loads the data after a tap. `shift_closed`: a shift was closed on a device. `low_stock`: an item fell below its low-stock level. `device_silent`: a device has gone too long without syncing. Documented in the description of `registerPushToken`, and listed in `components.schemas` as `PushAlertPayload` (one field, `type`, required).

### BrowserErrorReport

Only if `lumio-web` O5 picks this route. No page contents, no form values, no session identifiers (`research/client-needs.md`).

| Field | Type, format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| message | string | required | min_length 1, max length open (R10) | Error text. |
| stack | string | nullable | max length open (R10) | Stack trace with file paths and line numbers. |
| pagePath | string | required | path only, no query, no fragment | Path of the page where it happened. |
| appVersion | string | required | | Version of the web app build. |
| occurredAt | string, date-time | required | | Browser clock. The server also logs its own receive time. |

## Operations

All operations also take the `x-request-id` parameter and send the `x-request-id` header. Every 2xx is the envelope with data in `result`, except `streamOwnerDashboard` (SSE frames) and `exportReport` (a file, if R4 picks a direct download). The exception is a team question (R16). Every error is `ErrorBody`. Shared errors the draft does not repeat: 401 and 403 from block 11 (auth area), 404 `E-100002`, 405 `E-100003`, 429 (rate limit, team item 4: shared block 10 code, not assigned yet), 500 `E-100001` and 503 `E-100004`.

### getSalesSummaryReport

- Method and path: `GET /api/reports/sales-summary`
- Tag: `reports`
- Caller: web back office.
- Auth and permission: cookie session. A permission to view reports. Names follow `<area>.<action>`, for example `reports.view`. The exact string and which templates hold it are open (O1, roles first slice, LUM-A-32).
- Request: query `businessDateFrom` (date, required), `businessDateTo` (date, required), `outletId` (uuid, optional). No `outletId` means every outlet in the caller's outlet scope.
- Response: 200, `result` is `SalesSummaryReport`. No paging: the range is bounded.
- Errors:
  - 400 `E-600001`: `businessDateFrom` is later than `businessDateTo`. Field `businessDateFrom`.
  - 400 `E-600002`: range longer than the maximum. The maximum waits on R2. Field `businessDateTo`.
  - 404 outlets block 18 code, not assigned yet: `outletId` is unknown. Field `outletId`.
  - 403 `E-600003`: `outletId` is outside the caller's scope. Field `outletId`.
  - 401 and 403: auth area.
- Rules:
  - Dates are business dates of each outlet. The server applies each outlet's cut-off and no client converts instants (item 21).
  - Reads rollup tables, never raw sales (`research/backend-architecture.md`).
  - Whether the current open business date is in the answer waits on R5.
  - A lapsed, read-only tenant may still call it (Fixed, 10 December 2026). Retention beyond 12 months waits on Q4b.
  - Read only, no side effects, no idempotency needed.
- Status: Proposal. Date rules are the working default of item 21. Existence and fields wait on O1, Q21 and R1.

### listItemSalesReport

- Method and path: `GET /api/reports/item-sales`
- Tag: `reports`
- Caller: web back office.
- Auth and permission: as `getSalesSummaryReport`.
- Request: query `businessDateFrom`, `businessDateTo`, `outletId` as above; `sort` (enum `businessDate`, `-businessDate`, `quantity`, `-quantity`, `itemsAmount`, `-itemsAmount`; default `-itemsAmount`); `page` and `pageSize` (names are a team point inside item 20).
- Response: 200, `result` is `ItemSalesRow[]`, with `meta.page`, `meta.pageSize` and `meta.total`. Offset paging with total, because the range bounds the list (item 20, bounded list).
- Errors: as `getSalesSummaryReport`, plus 400 for an unknown `sort` value or a bad `page` or `pageSize` (shared block 10 code, not assigned yet, invalid query).
- Rules: reads the per-product-per-day rollup. Ties sort by `businessDate`, `outletId`, `itemId` so paging is stable. Lapsed tenant may still call it.
- Status: Proposal. Waits on O1, R1, Q21 and team item 20 for the paging names.

### exportReport

- Method and path: `GET /api/reports/{report}/export`. The method and path hold only while R4 picks a direct download. A job resource would add a POST and a GET status route.
- Tag: `reports`
- Caller: web back office.
- Auth and permission: cookie session. A permission to export reports, proposed `reports.export`, which may be the same as viewing (O1).
- Request: path `report` (`ReportKind`); query `businessDateFrom`, `businessDateTo`, `outletId` as above.
- Response: waits on R3 (file format) and R4 (direct download or a background job, team item 6). Either way the numbers equal the matching report for the same query, and money in the file is whole rupiah.
- Errors: `E-600001`, `E-600002`, `E-600003` and the outlets block 18 code as above. A job shape would add one for an export that is not ready, new code in block 60.
- Rules: a lapsed, read-only tenant may still export (Fixed, 10 December 2026). `Content-Disposition` names a file with the report, the dates and the outlet. The export is read only. The size limit is part of R2. The path ends in an action segment, `export`, which waits on R18.
- Status: Proposal. Waits on R3, R4 and R18.

### getOwnerDashboard

- Method and path: `GET /api/owner-dashboard`
- Tag: `owner-dashboard`
- Caller: owner app.
- Auth and permission: bearer access token of the owner app (sign-in is another area). Which roles may use the owner app waits on R7. The permission name follows `<area>.<action>` and waits on O1 and LUM-A-32.
- Request: no parameters. It shows each outlet's current business date.
- Response: 200, `result` is `OwnerDashboard`. No paging: the outlets of a tenant are few.
- Errors: 401 and 403 from the auth area. No other.
- Rules:
  - Initial load, and the reload after a stream reconnect.
  - Limits outlets to the caller's scope.
  - Reads an intraday source for today's totals and never raw sales, because daily rollups cannot give live totals. Which source waits on R5.
  - A lapsed tenant may call it, because it is a read-only report view (assessment, confirm with the owner under R9).
  - If item 15 falls back to polling with ETag, this route would carry the ETag. Not drafted.
- Status: Proposal. Waits on item 15, R6, R7, R9 and O1 for the first slice.

### streamOwnerDashboard

- Method and path: `GET /api/owner-dashboard/events`
- Tag: `owner-dashboard`
- Caller: owner app. Not the web back office (team item 27, working default A: bearer token only, no cookie session).
- Auth and permission: bearer access token. Same permission as `getOwnerDashboard`.
- Request: header `Last-Event-ID` (optional, string). No query parameters.
- Response: 200 `text/event-stream`. Events are `OwnerDashboardEventName`. The first frame is a `dashboard` event with the full body. A `dashboard` event follows when totals change. What detects a change waits on the intraday source (R5). The server sends keep-alive comments, with an interval that is open (`stack.md`, layer 1: the default is undocumented).
- Errors:
  - 503 `E-600004`: the semaphore cap on open streams is reached. Sends `Retry-After`. The cap value waits on the VM measurement (item 15).
  - 401: the token is expired at connect time.
  - 403: auth area.
- Rules:
  - Only one-way data, read only (Q12).
  - Closes cleanly when the access token expires: sends `closing` with `token_expired`, then ends the stream.
  - Resume by event id: the stream starts with a full `dashboard` event after any reconnect, because a dropped LISTEN connection already triggers a full refresh (`stack.md`, layer 10). Whether `Last-Event-ID` replays missed events instead waits on R8.
  - The request timeout layer must not cut this route (`stack.md`, layers 1 and 4).
  - Tenant filtering is done in application code, because the fan-out bypasses RLS, so a cross-tenant test is required (`stack.md`, layer 10).
  - No idempotency concern.
- Status: Working default (team item 15 for SSE with a hard cap, item 27 for bearer only). The event names, the frame shape and the resume rule are proposals (R8). The envelope exception is R16.

### registerPushToken

- Method and path: `PUT /api/push-tokens/current`
- Tag: `push-tokens`
- Caller: owner app, after sign-in and whenever FCM gives a new token.
- Auth and permission: bearer access token of the owner app.
- Request: body `PushTokenRequest`.
- Response: 200, `result` is `PushTokenRegistration`.
- Errors:
  - 400 shared block 10 code, not assigned yet (bad body): the token is empty or too long. Field `token`.
  - 401 and 403: auth area.
- Rules:
  - Idempotent. `current` means the caller's own owner-app sign-in session. The call replaces the token stored for that session, so a changed FCM token needs no delete first. Whether a token binds to a sign-in session or to an app install waits on R12 and on the owner app token design.
  - The FCM sender is a background job (team items 6 and 24). It sends a data message that holds only `PushAlertType`.
  - Whether a read-only tenant may register waits on billing's question on writes by a read-only tenant.
  - Residency check for FCM is open (`research/data-protection.md`, assessment).
- Status: Working default (team item 24, A). The route shape is a proposal (R12).

### deletePushToken

- Method and path: `DELETE /api/push-tokens/current`
- Tag: `push-tokens`
- Caller: owner app, at sign-out.
- Auth and permission: bearer access token of the owner app.
- Request: no parameters.
- Response: 200, `EmptySuccessBody`. Idempotent: deleting when none is stored also returns 200.
- Errors: 401 and 403 from the auth area.
- Rules: the server also drops the token when the session is revoked or the sign-in is deleted. Without this, a signed-out phone would still get alerts.
- Status: Proposal. New question R12 (the docs name only registration and update).

### createBrowserError

- Method and path: `POST /api/browser-errors`
- Tag: `client-reports`
- Caller: web back office, including pages before sign-in.
- Auth and permission: none, because errors happen on the sign-in page too. The route has its own small body limit and a per-IP rate limit (team item 4). There is no session, so no CSRF token. The `Origin` and Fetch Metadata checks of team item 23 still apply, as on every unsafe method.
- Request: body `BrowserErrorReport`.
- Response: 200, `EmptySuccessBody`.
- Errors:
  - 400 shared block 10 code, not assigned yet (bad body): a field is missing or too long.
  - 413 shared block 10 code, not assigned yet: body over the limit.
  - 429 shared block 10 code, not assigned yet: rate limit.
- Rules:
  - Writes one JSON log line with the request id and the tenant id if a session exists. Personal fields are redacted (`stack.md`, layer 13).
  - Stores nothing in the database.
  - Not idempotent, and a repeat only adds a log line.
  - Subscription state does not apply: the route is open and writes only a log line.
- Status: Proposal. Waits on `lumio-web` O5 and team item 11.

## Open questions

| Id | Question | Who decides | Operations waiting |
|---|---|---|---|
| O1 | First slice of each release 1 feature: which reports exist, their fields, and which role templates view or export them. | Owner | `getSalesSummaryReport`, `listItemSalesReport`, `exportReport`, `getOwnerDashboard` |
| Q21 | The bill calculation order fixes what `SalesTotals` contains. Release 1 has no cash rounding (assessment). | Owner | all report and dashboard operations |
| Q4b | Retention (12 months) limits how far back a read-only tenant can report. | Owner | report operations |
| Item 20 | Names of the paging fields: `page`, `pageSize`, `meta.page`, `meta.pageSize`, `meta.total` (proposed). | Team | `listItemSalesReport` |
| Item 15 | Number of open streams the cap allows, keep-alive interval, per-stream memory, measured on the VM. SSE or polling with ETag. | Team | `streamOwnerDashboard`, `getOwnerDashboard` |
| Item 24 | FCM residency check and credentials. Thresholds for `low_stock` and for how long a device may stay silent before `device_silent`. | Team (residency: owner, O10) | `registerPushToken` |
| `lumio-web` O5 | Does the web app send browser errors to this API at all? Proposal: yes, browser errors only, no CSP reports (C75). | Owner (web repository) | `createBrowserError` |
| Item 11 | Where error data goes (hosted service or own logs). | Team | `createBrowserError` |
| R1 (new) | Which reports does release 1 have beyond sales summary and item sales (for example by tender, by hour, by staff)? | Owner | report operations |
| R2 (new) | Maximum date range per report and export call, and the `statement_timeout` for one report. | Team | all report operations |
| R3 (new) | Export file format: CSV, XLSX or both, and the character set and delimiter. | Owner | `exportReport` |
| R4 (new) | Export transport: a direct download in the response, or a background job with a status and a download link. | Team | `exportReport` |
| R5 (new) | Do reports include the current open business date? That needs an intraday source (rollups that update during the day, not only daily). The dashboard needs it for today's totals either way. | Team | report operations, `getOwnerDashboard`, `streamOwnerDashboard` |
| R6 (new) | What does `allOutlets` sum when outlets are on different business dates? | Owner | `getOwnerDashboard`, `streamOwnerDashboard` |
| R7 (new) | Which roles may sign in to the owner app: Owner only, or Manager too? | Owner | dashboard and push operations |
| R8 (new) | SSE frame shape: bare JSON or the envelope. Does `Last-Event-ID` replay missed events, or does every reconnect get a full snapshot? | Team | `streamOwnerDashboard` |
| R9 (new) | Does a lapsed, read-only tenant keep the owner dashboard and push alerts? Fixed names only reports and export. | Owner | `getOwnerDashboard`, `streamOwnerDashboard` |
| Billing question on writes by a read-only tenant | Whether a read-only tenant may register a push token. Owned by the billing area. | Owner | `registerPushToken`, `deletePushToken` |
| R10 (new) | Maximum length of the FCM token, of a browser error message and of a stack. | Team | `registerPushToken`, `createBrowserError` |
| R11 (new) | Does the open route need any anti-abuse rule beyond a rate limit? Proposal: the `Origin` check, Fetch Metadata and a rate limit per IP, and no CSP reports (C75). | Team | `createBrowserError` |
| R12 (new) | Push token binding: one per sign-in session (as drafted) or several per user. Does the owner app need to delete a token at sign-out. Can an owner switch alert types off per outlet. | Team | `registerPushToken`, `deletePushToken` |
| R13 (new) | Do reports show which outlets still have devices with unsynced sales, since late-synced sales change past days? Today only `dataAsOf` says so. | Owner | report operations |
| R14 (new) | Do totals net off refunds? Proposal (C2): `totalAmount` stays gross, and `refundAmount` and `refundTaxAmount` show refunds beside it, so a report shows gross, refunds and net. The business date a refund counts on is the question owned by sales-refunds. | Owner to confirm | `SalesTotals`, all report and dashboard operations |
| R15 (new) | Does the app need an alert inbox endpoint, or does a tap open the existing shift, stock or device screens? | Owner | none yet |
| R16 (new) | Record the exception to "every 2xx is the envelope" for SSE frames and file downloads. | Team | `streamOwnerDashboard`, `exportReport` |
| R17 (new) | Export of sales and refunds: does release 1 need it, in what shape? No operation is drafted. | Owner | none yet |
| R18 (new) | Allow action path segments such as `/export` (one question for all drafts: `POST /{id}/<action>` paths). | Team | `exportReport` |
| `lumio-desktop` O14, O11 and the Android notes | Crash ingest, APK hosting and the update manifest. No endpoint until a client says it needs one. | Owner (client repositories) | not drafted |

## Overlaps

- `outletId`, outlet name and time zone: the outlets area owns the outlet resource. `OwnerDashboardOutlet.outletName` copies a field from it.
- Day-close report per outlet and business date, shift reports and device last sync: the till close area. It shares the business-date rule and may share `SalesTotals` for the per-tender totals.
- Item names, `itemId` and the sale line snapshot: the catalogue and sales areas. `ItemSalesRow.itemName` takes the snapshot name.
- Low stock level and the stock alert source: the stock area owns the threshold. This area only sends the push.
- Owner app sign-in, refresh tokens and role check for the owner app: the identity area. `registerPushToken` and the stream depend on its session identity and on how a revoked session ends.
- Device silent threshold and device last sync: the devices area (or sync area) holds the field the alert job reads.
- Subscription state: the billing area owns the read-only state that decides what a lapsed tenant may call. This draft names report, export, browser error and token calls as allowed.
- Shared error codes: bad body, invalid query, 413 and 429 belong to block 10. This draft uses block 60 only for `E-600001` to `E-600004`.
- Refund business date: the sales-refunds area owns the question.
- Price mode: stored on each sale as `isTaxInclusive` (sync area). Totals with and without PBJT follow it, and reports never read the current switch.
- Writes by a read-only tenant: the billing area owns the question.
- Paging and sorting `meta` names: defined once for every list endpoint (team item 20).
- Cookie session security scheme and CSRF header: the identity area. `createBrowserError` is the one unauthenticated unsafe method this draft adds.
