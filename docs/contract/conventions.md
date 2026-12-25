# Contract conventions

The area files of this folder share these rules, and each cites a section by name instead of restating it.
A rule marked proposal was accepted on 19 December 2026 as the basis to build on (`questions.md`, under the id given). The mark means that the owner can still change it, not that it is unbuilt.

## Path prefix

There is no path prefix. The API has its own host, `api.lumiopos.com`, so a path in this folder is the whole path: `GET /health/ready` is `https://api.lumiopos.com/health/ready`. A path that starts with `/api` matches no route and answers the JSON 404. Decided by the owner on 22 December 2026 (LUM-105, row 22 of `questions.md`).

A path under `/platform` answers 404 on every host but the one of the console of Lumio staff, which reaches the API under `/api` like the web back office (`platform.md`, "Host and credentials").

The web back office shares one origin with the API in the browser, under `/api` on the host of the web app (decided by the owner for `lumio-web` on 22 December 2026). The proxy of that host removes the prefix before it calls the API (`handle_path /api/*` in Caddy), and the web client sets `/api` as its base URL, so the browser sees one origin and `Sec-Fetch-Site: same-origin`, the `__Host-` cookie and the origin check hold. Row 23 of `questions.md` relies on this. The block of the web host imports the snippets `lumio_tls` and `lumio_api` of `deploy/caddy/Caddyfile`. Without `lumio_api` the API sees the address of Cloudflare, and every shop shares one rate limit.

## Envelope, errors and request id

The envelope, the `x-request-id` header and parameter, `ErrorBody` and the rule that every operation lists its 4xx and 5xx are in `.claude/rules/openapi.md`, "Operations". The field-error shape (`field`, `code`, `message`, `_root`) is `../open-questions.md` item 19. Proposal (row 19): a validation failure answers 400, a state conflict answers 409, and a nested field is a dot path such as `items.0.price`.

## Shared failures

Every code below exists in `src/api/error.rs`. The area files use the name in brackets. Proposal (C108).

| Name | Status | Meaning |
|---|---|---|
| `E-100001` | 500 | An unexpected error in the service. |
| `E-100002` | 404 | No route matches the path. |
| `E-100003` | 405 | The path exists but not for this method. The `Allow` header lists the methods it accepts. |
| `E-100004` | 503 | The database cannot serve the request now, a statement ran past its time limit, or PostgreSQL stopped the request to end a deadlock. Retry later. Settled by the session on 21 December 2026 (LUM-64), the deadlock on 25 December 2026 (LUM-323). |
| `E-100005` (`invalid_body`) | 400 | The body does not match its schema or breaks a rule that no area owns. `field` names the cause. A JSON body that has not arrived after 30 seconds answers it too, on `_root`, except on `pushOperations`. Nothing is stored then, and the same request may be sent again. Settled by the session on 23 December 2026 (LUM-114). |
| `E-100008` (`invalid_query`) | 400 | A query or path parameter is missing, malformed or out of range. `field` names the parameter, a path parameter included. A query that cannot be read as a whole, such as a number that is not a number, an unknown enum value or a missing required parameter, is on `_root`, as a body is. Settled by the session on 22 December 2026 (LUM-90). |
| `E-100011` (`invalid_cursor`) | 400 | The cursor is malformed. `field` is `cursor`. A cursor time before 4714 BC, which no row has, is malformed too. |
| `E-100009` (`id_conflict`) | 409 | A create repeats an `id` with another body (see "Creating a record"). |
| `E-100010` (`tenant_read_only`) | 403 | The tenant is `read_only` and the write is not on the allow-list (see "Read-only tenant"). |
| `E-100006` (`payload_too_large`) | 413 | The body is over the limit of the operation: 16 KiB where no credential is needed, and 256 KiB elsewhere. `pushOperations` takes 1 MiB, `uploadItemPhoto` 6 MiB and `createBrowserError` 64 KiB. Settled by the session on 23 December 2026 (LUM-114). |
| `E-100007` (`rate_limited`) | 429 | A budget is used up: one of the client, or the hourly limit of set-up links, which is one for the whole service (`platform.md`, "Set-up link"). `Retry-After` and `meta.retryAfterSeconds` give the whole seconds to wait, at least 1. `meta.retryAfterSeconds` is in no other response. |

A proxy in front of the API can answer by itself, for example with a status from 520 to 526 (<https://developers.cloudflare.com/fundamentals/reference/error-responses/>, checked 22 December 2026). Its body is not an `ErrorBody` and it has no `x-request-id`, so clients go by the status. After a 524 or an `E-100004` the write may already be stored, so a client repeats a write with the same `id`, as in "Creating a record": a repeat with the same body returns the same record. Settled by the session on 23 December 2026 (LUM-128).

Besides the budgets per client address of the public and device routes, one budget is kept per device: the staff PIN checks of `createRefund`, 30 in 10 minutes, answered with `E-100007` and counted by the handler after the body, the device state, the read-only state and the lock of the profile have passed, because the address of a till is shared by a whole shop and the device is known only after the credential is read. It counts every check that hashes, for an unknown profile too, and nothing else. It lives in the memory of the process, as the others do, and a full table lets a new device through, because the permits that cap the hashes at the same time still bound the CPU. Settled by the session on 21 December 2026 (LUM-74), with the figure an assessment: a till refunds a few times an hour, and 30 is one PBKDF2 run every 20 seconds.

A missing or expired credential (401) and a missing permission (403) come from the auth area (block 11). An unknown outlet or an outlet outside the scope comes from the outlets area (block 18). A device state comes from the devices area (block 17). This folder defines none of them. The drafts write `invalid_body` and `payload_too_large` by name. Their codes are `E-100005` and `E-100006`. `rate_limited` is `E-100007`, `invalid_query` is `E-100008`, `id_conflict` is `E-100009`, `tenant_read_only` is `E-100010` and `invalid_cursor` is `E-100011` (settled by the session on 19 December 2026).

## Paging and sorting

Item 20 of `../open-questions.md` fixes offset paging for bounded lists and a cursor for long lists, and leaves the names open. Proposal (row 20):

- Offset lists take `page` (from 1) and `pageSize` (1 to 200, default 50) and return `meta.page`, `meta.pageSize` and `meta.total`.
- Cursor lists take `cursor` and `limit` (1 to 200, default 50) and return `meta.nextCursor` and `meta.hasMore`. They return no total.
- `result` is the array of rows. `sort` takes a camelCase field name, with `-` in front for descending order (C113).
- A list that is ordered by a name ignores letter case, so "ayam" comes before "Zuppa" whatever locale the database has. Settled by the session on 23 December 2026 (LUM-123).
- The sync pull is not a list. It keeps its own cursor in `result` (`sync.md`).

## Money, quantities, dates and names

Money, quantities and dates follow `../open-questions.md` items 18 and 21, and field text follows `.claude/rules/openapi.md`, "Schemas and fields". Item 18 leaves the rounding rule open. Proposal (row 18): a percent amount is rounded half up to whole rupiah, per bill, and that of a line discount on its line. The names below are proposals (C113):

- A money field ends in `Amount`. A cost field is a decimal string with up to 9 whole digits and 4 places, stored as whole ten-thousandths of a rupiah. Settled by the session on 21 December 2026 (LUM-57).
- A quantity is a decimal string with up to 3 places. The recipe and modifier amounts (`IngredientQuantity`) also have at most 9 whole digits and are stored as whole thousandths, and the API writes them without a trailing zero. Settled by the session on 20 December 2026 (LUM-54). A rate is a percent written as a decimal string, such as `"11"` or `"11.5"`.
- A boolean starts with `is` or `has`. An enum value is snake_case. A tag is lowercase kebab-case.
- A date filter is `businessDateFrom` and `businessDateTo`, both inclusive.

## Creating a record

The client sends the `id` (UUID) of every new record. A repeat with the same body returns the same record. The same `id` with another body is `id_conflict`. Proposal (C86). The server accepts any valid UUID (C49). Two creates are exceptions. `createEnrolmentCode` takes no `id` (`devices.md`). For `importItems` the server makes the ids of the new items and categories, because a repeated import finds them by barcode or name. Settled by the session on 23 December 2026 (LUM-138). The options of a modifier group are records too: the client makes their ids, and the server makes the id of an option that comes without one (`catalogue.md`, "ModifierOptionInput"). Settled by the session on 25 December 2026 (LUM-296).

A till may hold a new record that a staff member made while there was no internet, such as an item, a modifier option, a recipe, a staff member, a discount or a payment method. Settled by the session on 25 December 2026 (LUM-297), as the following points:

- The till sends the record before the sale, the refund, the shift, the stock record and the change that names it, and it sets the PIN of a new staff member before a call that is signed for this person. When the server refuses the record, the till still sends what names it.
- The server keeps a sale that names an item, a payment method or a staff member that it does not know, and a shift operation that names such a staff member, with the flag `unknown_reference`. An unknown recipe, modifier option or discount raises no flag. A refund that names an unknown payment method or staff member counts only its cash until the till sends it again (`sync.md`, "How a till refunds").
- A record that comes later changes nothing in a sale that is stored: the flag stays, an unknown item has no cost, and an unknown item or recipe took nothing out of stock.

## Replacing a record

A `PUT` replaces the whole record and the last one wins. The server compares no version, so the client reads the record again right before it sends, and asks the user when it differs from what the form was opened with.

A till may hold a change that a staff member made while there was no internet. It sends the change once it is online, for the person who made it (`devices.md`, "The signed person"). The last change made wins, field by field, and the till decides that before it sends. Settled by the session on 25 December 2026 (LUM-296):

1. The till keeps the value that it found and the new value of each field that the person changed, and the time of the change. It takes the time from its own clock, corrected with the `serverTime` of its last sync.
2. It reads the record again right before it sends, and decides from this one read about every change of the record that waits, whoever made it, because its own `PUT` moves `updatedAt` too.
3. A field that still has the value that the till found gets the new value. One that has the new value already is done.
4. A field with another value was changed by somebody else too. It gets the new value when the change on the till is later than `updatedAt`, which counts for the whole record and moves with an earlier call of the till too. Else the value of the server stays, and so it does where `updatedAt` does not move with the field, because nothing says then when it changed. The till tells the person in each case, who can make the change again.
5. It sends one `PUT` for each person, with the fields that this person changed. Before each one it reads the record as that person, and the body is this record with only these fields changed. So a second `PUT` keeps what the first one wrote, and a cost that the person before could not see is not sent as `null`. With no field left to change, the till sends nothing.

After a call without an answer the till starts at step 2 again, and finds its own values when the call was stored.

A `PATCH` follows the same steps, and its body holds only the fields that the person changed. Settled by the session on 25 December 2026 (LUM-297).

## Credentials and permissions

A back-office session, its timeouts, the cookie and the CSRF header are `../open-questions.md` item 23. A device calls with a device credential. A device call names the staff member in `staffId`, and a back-office call takes the user from the session. For `createRefund` the device call also proves the staff member with `staffPin`, checked against the PIN verifier (C99). On a route that a till calls for the staff member who is signed in on it, the signed header `x-lumio-staff` names the person, and the role of that person decides (`devices.md`, "The signed person"). Settled by the session on 24 December 2026 (LUM-294). Every write records its audit entry in the same transaction (C114). A write that changes nothing records no entry. Permission names follow `<area>.<action>`, with the area in plural kebab-case and the actions `view` and `manage` plus named exceptions such as `sales.refund`. The list is in `roles.md`, and the sign-in, tokens and the 401 and 403 cases are in `auth.md`. Proposal (C50).

The device credential has three states. Proposal (C109). A locked device is past the 7-day offline limit. A sync call that answers 200 or 429 counts as contact, one that answers 400, 409 or 413 does not (C60, `sync.md`, "pushOperations", Contact). A revoked device is accepted by `pushOperations` and `refreshDeviceToken` only and gets 403 on every other route.

| Operation | `active` | `locked` | `revoked` | Tenant `read_only` |
|---|---|---|---|---|
| `pushOperations` | yes | yes | yes | yes |
| `pullChanges` | yes | yes | 403 | yes |
| `refreshDeviceToken` | yes | yes | yes, until the drain ends or 7 days after `revokedAt`, push-only tokens | yes |
| `getSubscriptionStatus` | yes | yes | 403 | yes |
| `listSales`, `getSale` | yes | yes | 403 | yes |
| `createRefund` | yes | yes | 403 | `tenant_read_only` |
| `listDevicePrinters` | yes | yes | 403 | yes |
| `createDevicePrinter`, `updateDevicePrinter`, `deleteDevicePrinter` | yes | yes | 403 | `tenant_read_only` |
| `listStockLevels`, `getStockLevel` | yes | yes | 403 | yes |
| `listStockAlerts`, with `x-lumio-staff` | yes | yes | 403 | yes |
| `createStockReceipt`, `createStockAdjustment`, `createWasteEntry`, `createStockCount`, `setLowStockThreshold`, with `x-lumio-staff` | yes | yes | 403 | `tenant_read_only` |
| `listCategories`, `listItems`, `getItem`, `listModifierGroups`, `getModifierGroup`, with `x-lumio-staff` | yes | yes | 403 | yes |
| `createCategory`, `updateCategory`, `createItem`, `updateItem`, `createModifierGroup`, `updateModifierGroup`, `createRecipeVersion`, with `x-lumio-staff` | yes | yes | 403 | `tenant_read_only` |
| `listStaff`, `getStaff`, with `x-lumio-staff` | yes | yes | 403 | yes |
| `createStaff`, `updateStaff`, `setStaffPin`, with `x-lumio-staff` | yes | yes | 403 | `tenant_read_only` |
| `deactivateStaff`, with `x-lumio-staff` | yes | yes | 403 | yes |
| `getOutlet`, `getOutletBillSettings`, `getOutletReceiptSettings`, `listTenders`, `listOutletTenders`, `listDiscounts`, `getDiscount`, with `x-lumio-staff` | yes | yes | 403 | yes |
| `updateOutlet`, `updateOutletBillSettings`, `updateOutletReceiptSettings`, `createTender`, `updateTender`, `replaceOutletTenders`, `createDiscount`, `updateDiscount`, with `x-lumio-staff` | yes | yes | 403 | `tenant_read_only` |
| `getSalesSummaryReport`, `listItemSalesReport`, `listItemSalesTotals`, `getCashSummaryReport`, `listCashMovementReport`, `listDayCloseReports`, `getDayCloseReport`, `listDayCloseTenderPayments`, `listShifts`, `getShiftReport`, with `x-lumio-staff` | yes | yes | 403 | yes |

A device sends `x-lumio-app` on `pullChanges` and `pushOperations`: `cashier-android` or `cashier-desktop`. It picks the minimum version that the answer compares `clientVersion` with. Settled by the session on 20 December 2026 (LUM-48).

`listSales`, `getSale` and `createRefund` serve a device only for the outlet of the device, and only while the device is online. A till records its refunds as `refund.create` of `pushOperations`, with and without internet, and `createRefund` is for a till that checks a PIN. The stock operations serve a device for its own outlet only too. `listStockLevels` and `getStockLevel` need no staff member and do not read `x-lumio-staff`, and the others answer 401 `E-110006` without it. Settled by the session on 24 December 2026 (LUM-294). The operations of the staff, the outlet, the shifts and the reports serve a device for its own outlet only, and so do `listOutletTenders` and `replaceOutletTenders`. The other operations of the payment methods, and those of the catalogue and the discounts, serve it for the whole tenant, because these records belong to no outlet ("Outlet scope"). Settled by the session on 25 December 2026 (LUM-297). Enrolment and the staff PIN operations are defined by blocks 16 and 17.

## Outlet scope

An outlet named in the path or the query that is outside the caller's scope answers 403. A record looked up by its id that sits in an outlet outside the caller's scope answers 404, the same as an unknown id. Proposal (C110). The scope of a device, and of a staff member on it, is the outlet of the device. Settled by the session on 24 December 2026 (LUM-294).

A write that applies in every outlet, such as one of the catalogue, a payment method or a discount, needs a person who works in all outlets, else 403 `E-180002`. The profile decides that, also on a till: its scope stays its own outlet, and a manager who works in all outlets can change an item there. Settled by the session on 25 December 2026 (LUM-296, LUM-297).

## Read-only tenant

What a tenant, its devices and its people may do while it is suspended is what `read_only` allows (`billing.md`, "Extension and suspension").

In the state `read_only` (`CLAUDE.md`, "Fixed", billing) every write of the back office is refused with `tenant_read_only`, except these operations. The list is a proposal (C1) and lives only here.

- `getSubscriptionStatus`, `getSubscription`, `getBillingPlan`, `updateSubscriptionInterval`, `listInvoices`, `getInvoice`.
- `revokeDevice`, `deactivateStaff`, `cancelInvitation` (settled by the session on 20 December 2026: it only removes access), and `createEnrolmentCode` with a `deviceId` (re-enrolment of an existing device).
- `createSession`, `deleteSession`, `createAppSession`, `refreshAppSession`, `confirmPasswordReset`, `changePassword` and `acceptInvitation`, which change no business data or finish a write that a manager made before the lapse.
- `registerPushToken`, `deletePushToken` and `createBrowserError`, which change no business data.
- `allowSupportAccess`, `refuseSupportAccess` and `endSupportAccess`, which change no business data (`support-access.md`). Not built yet (LUM-360).
- `createOutlet`, only while the tenant has no outlet that is not archived. Without it such a tenant could never be invoiced, because an invoice counts the active outlets, and could never pay its way back. The check runs under the lock of the subscription row, so of two creates at the same time only one passes. Selling stays blocked until the first invoice is paid. Settled by the session on 22 December 2026 (LUM-110).

The device operations follow the table above. `enrolDevice` and `refreshDeviceToken` take no tenant state check. Ingest never refuses a sale with `tenant_read_only`.

## Cost fields

Every response field whose name contains `Cost` is null unless the caller holds the cost permission, `costs.view` (C3). A device credential never holds it (C111), and reads costs in two places: the pull of `cashier-desktop` carries the typed costs (`sync.md`, "pullChanges"), and `listStockLevels` and `getStockLevel` show what a unit costs in the outlet of the device. So the till has them without internet, and it shows them only to a staff member with `costs.view`. `getSale` for a till still has none. For a staff member whom a till names in `x-lumio-staff` the role of the person counts. Settled by the session on 24 December 2026 (LUM-294, LUM-298). The same holds for `grossProfitAmount` and `uncostedAmount`. An export leaves these cells empty. Settled by the session on 23 December 2026 (LUM-141). `getProfitReport` needs `costs.view` (LUM-142) and `expenses.manage` (LUM-155). Settled by the session on 23 December 2026.

## Caching

Every response carries `Cache-Control: no-store`. Proposal (C112).

## Error blocks

Error codes are `E-<block><serial>`, as in `src/api/error.rs`. Proposal (C51).

| Block | Area |
|---|---|
| 10 | Shared |
| 11 | Auth |
| 12 | Billing |
| 13 | Roles and permissions |
| 14 | Selling settings |
| 15 | Shifts and till close |
| 16 | Staff and PINs |
| 17 | Devices and enrolment |
| 18 | Outlets, legal entities and tenant |
| 19 | Support access, the side of the shop |
| 20 | Sync |
| 21 | Catalogue |
| 22 | Stock |
| 40 | Sales and refunds |
| 60 | Reports, expenses, owner dashboard, push tokens and browser errors |
| 70 | Platform console |
