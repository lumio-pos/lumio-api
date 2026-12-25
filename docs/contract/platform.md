# Platform console contract draft

Slice 1 of the platform console, for the staff of Lumio, and from slice 2 extending and suspending a shop. Built: the tables, `lumio-admin owner-link` with its entry in the log, the purge of the log after 3 years, the end of all access after a restore, the host of the console, and the operations `createPlatformSession`, `getPlatformSession`, `deletePlatformSession`, `startPlatformSetup`, `completePlatformSetup`, `listPlatformTenants`, `getPlatformTenant`, `listPlatformInvoices`, `getPlatformInvoice`, `markPlatformInvoicePaid`, `listPlatformStaff`, `createPlatformStaff`, `updatePlatformStaff`, `deletePlatformStaff`, `createPlatformSetupLink`, `listPlatformRoles`, `createPlatformRole`, `updatePlatformRole`, `deletePlatformRole`, `listPlatformAuditEntries` and `listPlatformAuditActors`, with the emails that hold a set-up link. Not built yet (LUM-357): `extendPlatformTenant`, `suspendPlatformTenant`, `unsuspendPlatformTenant` and everything below that names an extension or a suspension, with the codes `E-700019` to `E-700025` and the filter `state` of `listPlatformTenants`. Paths follow `conventions.md`, "Path prefix". It follows the PRD "Platform console". Error codes use block `70`.

## Scope

- Lumio staff sign in to the console at `console.lumiopos.com`, manage staff and roles, find a shop, see invoices, mark an invoice paid and read the log of what staff did. Basis: owner decision of 23 December 2026.
- The PRD says shop where this API says `tenant`. "Staff" in this file is the staff of Lumio, never the staff of a tenant (`staff.md`). "Owner" is the built-in role of the console, never the Owner role of a tenant (`roles.md`).
- Staff accounts are separate from tenant accounts, and there is no sign-up. One email may have both, and nothing of one works in the other. Basis: owner decision of 23 December 2026.
- Every staff member signs in with a password and a second factor, whatever the role. Basis: owner decision of 23 December 2026. The second factor is a 6-digit code from an authenticator app, with recovery codes. Basis: team choice in the PRD, section 13, question 8.
- Owner is the only built-in role, and several people can have it. The Owner creates every other role and picks its permissions. Basis: owner decision of 23 December 2026. Each staff member has exactly one role. Basis: proposal of the PRD, section 7.
- Managing staff and roles belongs to the Owner role and is not in the permission list, so no role can be given it. Basis: owner decision of 23 December 2026. Suspending a shop, ending a suspension and extending a shop beyond the limit of a role are Owner only as well.
- No response holds a sales figure. Basis: owner decision of 23 December 2026.
- Every action of a staff member goes to a log that nobody can change, kept for 3 years. Basis: owner decision of 23 December 2026.
- Not in this draft: till health and support access (slice 3), and what the PRD puts out of scope, such as editing an invoice, a partial payment or acting as a user of a shop.

## Resources

Types, formats and naming follow `conventions.md`, "Money, quantities, dates and names". Names here start with `Platform`, so no schema is mistaken for one of a tenant.

### Host and credentials

The paths of this file exist on the host of the console only. A request to a path under `/platform` whose `Host` is not the console answers the JSON 404 `E-100002`, with or without a credential, and so does every such path while the console is off, because its settings are missing or wrong. The console calls the API on its own host under `/api`, and the proxy of that host removes the prefix, as the web back office does (`conventions.md`, "Path prefix").

| Scheme | Carrier | Used by |
|---|---|---|
| `platformSession` | Cookie `__Host-lumio_console`, set by `createPlatformSession` with `Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict`. It holds an opaque token of 64 lowercase hex characters. | The console. |
| `csrf` | Header `x-csrf-token`, holding `csrfToken` of the `PlatformSession`. Required with `platformSession` on every unsafe method (POST, PATCH, DELETE). | The console. |

The token is stored only as a hash. The cookie of a tenant user, a bearer token of the owner app and a device credential are not read on these paths and answer 401 `E-110006`. The cookie of the console is not read on any other path.

### Permission list

The enum `PlatformPermission`. A new permission is added by the release that builds its feature.

| Permission | Meaning |
|---|---|
| `invoices.view` | See the invoices of every shop, with their amounts. |
| `invoices.mark-paid` | Mark an invoice paid. It works only together with `invoices.view`, because the dialog shows the invoice. |
| `tenants.extend` | Extend a trial or a grace period, within the limit of `extendPlatformTenant`. It works only together with `invoices.view`, because the dialog shows the open invoice. |
| `audit.view` | Read the log of staff actions. It works only together with `invoices.view`, because the entry of a payment shows its total. |

Every signed-in staff member sees the shops, their outlets and their subscription state, and no permission is named for it. The Owner role holds every permission. Managing staff and roles, and suspending a shop, have no permission name, so a request that puts such a name in a role is refused like any unknown name.

### PlatformSession

The signed-in staff member. `createPlatformSession` and `getPlatformSession` return it as `result`.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `staffId` | string, uuid | required | read-only | The staff member. |
| `name` | string | required | read-only | |
| `email` | string | required | read-only | Lowercase. |
| `role` | `PlatformRoleRef` | required | read-only | The role, as it is now. |
| `permissions` | array of string, enum `PlatformPermission` | required | read-only | Every permission of the role. The Owner role lists all of them. |
| `csrfToken` | string | required | read-only | The value to send in `x-csrf-token`. |
| `idleExpiresAt` | string, date-time | required | read-only | When the session ends if no request comes: 30 minutes after the latest request, written at most once a minute, never past `expiresAt`. |
| `expiresAt` | string, date-time | required | read-only | When the session ends whatever happens: 8 hours after sign-in. |

The staff member and the role are read again on every request, so a change of role or permissions applies at the next request, and a removed staff member has no session.

### PlatformRoleRef

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `name` | string | required | read-only | |
| `isOwner` | boolean | required | read-only | True for the built-in Owner role. The console shows the staff and role pages when it is true. |

### PlatformSessionCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `email` | string | required | | Any letter case. |
| `password` | string | required | | |
| `code` | string | required | | The 6-digit code of the authenticator app, or a recovery code. |

A value that cannot be an email, a password or a code answers the same 401 as a wrong one. A field that is absent is `invalid_body`.

### PlatformSetupStart (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `token` | string | required | | The token of the set-up link, 64 lowercase hex characters. |

### PlatformSetup

What the set-up page shows.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | required | read-only | The name the Owner entered. |
| `email` | string | required | read-only | The address to sign in with. |
| `secret` | string | required | read-only, 32 characters of `A` to `Z` and `2` to `7` | The secret of the second factor, in Base32. Each call of `startPlatformSetup` makes a new one. |
| `expiresAt` | string, date-time | required | read-only | When the link ends. |

The console draws the QR code itself from `otpauth://totp/Lumio%20Console:<email>?secret=<secret>&issuer=Lumio%20Console` and shows `secret` as text for a phone that cannot scan. The secret never goes to a QR service.

### PlatformSetupComplete (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `token` | string | required | | The token of the set-up link. |
| `password` | string | required | 8 to 128 characters | The new password, under the rule of `auth.md`. |
| `code` | string | required | 6 digits | A code of the authenticator app for the latest `secret` of this link. |

### PlatformSetupResult

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `recoveryCodes` | array of string | required | read-only, 10 items, `XXXXX-XXXXX` | Shown once and stored only as hashes. |

### PlatformStaff

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `name` | string | required | 1 to 100 characters | |
| `email` | string | required | read-only, lowercase | It never changes. Another address is another staff member. |
| `role` | `PlatformRoleRef` | required | | |
| `hasAccess` | boolean | required | read-only | True when the person has finished the set-up and can sign in. |
| `setupLinkExpiresAt` | string, date-time | nullable | read-only | When the pending set-up link ends. It can be in the past, and the Owner then sends a new link. `null` when there is no link. |
| `createdAt` | string, date-time | required | read-only | |

A person has either finished the set-up or has a set-up link, never both. After a restore of the database a person has neither, until an Owner sends a link. So `hasAccess` says whether the person can sign in, and an empty `setupLinkExpiresAt` does not.

### PlatformStaffCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | client-made | Id of the new staff member. |
| `name` | string | required | as `PlatformStaff.name` | |
| `email` | string, email | required | unique | Where the set-up link goes. |
| `roleId` | string, uuid | required | a role of the console | |

### PlatformStaffUpdate (request body)

Any of these fields. A field that is absent stays as it is.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | optional | as `PlatformStaff.name` | |
| `roleId` | string, uuid | optional | a role of the console | |

### PlatformRole

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `name` | string | required | 1 to 60 characters, unique whatever the letter case | |
| `isOwner` | boolean | required | read-only | True for the one built-in role. |
| `permissions` | array of string, enum `PlatformPermission` | required | unique values, in the order of the permission list | May be empty: such a role sees the shops and nothing else. The Owner role lists all of them. |
| `createdAt` | string, date-time | required | read-only | |

### PlatformRoleCreate (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | client-made | Id of the new role. |
| `name` | string | required | as `PlatformRole.name` | |
| `permissions` | array of string, enum `PlatformPermission` | required | unique values | |

### PlatformRoleUpdate (request body)

Any of these fields. A field that is absent stays as it is.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | string | optional | as `PlatformRole.name` | |
| `permissions` | array of string, enum `PlatformPermission` | optional | unique values | The whole new list. It replaces the old one. |
| `shownPermissions` | array of string, enum `PlatformPermission` | optional | unique values | The permissions that the person saw when they made the change, in any order. |

### Subscription state of a shop

`SubscriptionStatus` and `Subscription` in the schemas below are those of `billing.md`, with one difference. The console gets the status of a suspended shop as its dates give it, so staff see what the shop returns to, while the shop itself sees `read_only`. Only `sellingAllowed` is `false` and `deletionScheduledAt` is `null` for both. Settled by the session on 25 December 2026 (LUM-357).

### PlatformTenant (list row)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `name` | string | required | read-only | |
| `createdAt` | string, date-time | required | read-only | When the shop signed up. |
| `subscriptionStatus` | `SubscriptionStatus` | required | read-only | As in `billing.md`, worked out at the time of the request. |
| `activeOutletCount` | integer | required | read-only, minimum 0 | Outlets that are not archived. |

### PlatformTenantDetail

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `name` | string | required | read-only | |
| `createdAt` | string, date-time | required | read-only | When the shop signed up. |
| `subscription` | `Subscription` | required | read-only | As in `billing.md`: the state, the interval, the trial, the paid period, the end of grace, the date of deletion and the number of active outlets. It holds no amount. |
| `outlets` | array of `PlatformTenantOutlet` | required | read-only | Active outlets first, then the archived ones, each by name. |
| `owners` | array of `PlatformTenantOwner` | required | read-only | Whom to contact: the active staff profiles with the Owner role and a back-office account. |
| `lastExtension` | `PlatformTenantExtension` | nullable | read-only | The latest extension of a trial or a grace period. `null` when the shop was never extended. |
| `graceEndsBefore` | string, date-time | nullable | read-only | An extended grace period has to end before this instant (`billing.md`, "Extension and suspension"). `null` unless the dates give `grace`. |
| `suspension` | `PlatformTenantSuspension` | nullable | read-only | The suspension that runs now. `null` while the shop is not suspended. |

`PlatformTenantOutlet` has `id` (uuid), `name` (string) and `isActive` (boolean). `PlatformTenantOwner` has `name` (string) and `email` (string).

`PlatformTenantExtension` has `days` (integer, minimum 1), `at` (date-time) and `actorName` (string). `PlatformTenantSuspension` has `at` (date-time), `actorName` (string) and `reason` (string), so every staff member who opens the shop sees why it is suspended. `actorName` is the name of the person at that time, which outlives the account. Both are stored apart from the log, which is purged after 3 years.

The detail never holds an invoice. The console reads the invoices of the shop with `listPlatformInvoices` and `tenantId`, which needs `invoices.view`.

### PlatformTenantExtend (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `days` | integer | required | 1 to 365 | How many days of 24 hours to add to the end. |
| `stateEndsAt` | string, date-time | required | | The `stateEndsAt` that the console showed to the person who confirms. It is compared as the API shows it, in milliseconds. |
| `reason` | string | required | 1 to 200 characters, no blank at either end and no control character | Why. It is in the log only. |

### PlatformTenantSuspend and PlatformTenantUnsuspend (request bodies)

`PlatformTenantUnsuspend` has one more field than the table, `suspendedAt` (date-time, required): the start of the suspension that the console showed to the person who confirms, compared in milliseconds.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `reason` | string | required | 1 to 200 characters, no blank at either end and no control character | Why. That of a suspension is in `PlatformTenantDetail` too, and that of its end is in the log only. |

### PlatformInvoice

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `number` | string | required | read-only | For example `INV-100001`. The shop writes it in the transfer note. |
| `status` | string, enum `InvoiceStatus` | required | read-only, `open` or `paid` | As in `billing.md`. |
| `tenant` | `PlatformInvoiceTenant` | required | read-only | The shop. |
| `buyerName` | string | required | read-only | The name of the shop when the invoice was issued. |
| `billingInterval` | string, enum `BillingInterval` | required | read-only, `monthly` or `yearly` | |
| `periodStart`, `periodEnd` | string, date-time | required | read-only | The period the invoice is for. |
| `issuedAt` | string, date-time | required | read-only | |
| `dueAt` | string, date-time | required | read-only | |
| `paidAt` | string, date-time | nullable | read-only | Midnight in WIB of the transfer date. `null` while it is open. |
| `paymentReference` | string | nullable | read-only | |
| `total` | integer, int64 | required | read-only | Whole rupiah, the sum of the lines. |

`PlatformInvoiceTenant` has `id` (uuid), `name` (string, the name now) and `subscriptionStatus` (`SubscriptionStatus`).

### PlatformInvoiceMarkPaid (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `total` | integer, int64 | required | | The total the console showed to the person who confirms. |
| `paidOn` | string, date | required | `YYYY-MM-DD` | The date the transfer was received, a WIB date as on the bank statement. |
| `reference` | string | optional, nullable | 1 to 64 characters | The bank reference. The dialog of the console asks for it every time, because it is the reason of the payment in the log. |

### PlatformAuditEntry

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | |
| `at` | string, date-time | required | read-only | Server time of the action. |
| `actorStaffId` | string, uuid | nullable | read-only | The account that acted. `null` for a server command, for the deletion job and for an entry written before the console existed. |
| `actorName` | string | required | read-only | The name of the person at that time, which outlives the account. For a server command it is the name typed at `--staff`, and for the deletion job `system`. |
| `action` | string | required | read-only | One of "Audit actions". |
| `tenantId` | string, uuid | nullable | read-only | The shop. `null` when the action is about no shop. |
| `tenantName` | string | nullable | read-only | The name of the shop at that time. `null` when `tenantId` is null, in a `tenant.deleted` entry, and in an entry written before the console existed. |
| `invoiceNumber` | string | nullable | read-only | |
| `details` | object | nullable | read-only | What changed. The keys are under "Audit actions". Never a password, a code, a secret or a token. |

### PlatformAuditActor

An account that has an entry in the log.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `staffId` | string, uuid | required | read-only | The account, for `actorStaffId` of `listPlatformAuditEntries`. |
| `name` | string | required | read-only | The name the account has now. For a removed account, the name in its newest entry. |
| `isRemoved` | boolean | required | read-only | True when the account was removed. The console then shows "(sudah dihapus)" after the name. |

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `invalid_cursor`, `id_conflict`, `rate_limited`, 500, 503): "Shared failures". Lists: "Paging and sorting". Creates: "Creating a record".
- Caller: the console with `platformSession`, and `csrf` on unsafe methods. 401 `E-110006` when no session is live: no cookie, unknown, signed out, expired, or the staff member was removed or got a new set-up link. 403 `E-110011` when the permission is missing, or the Owner role where an operation is Owner only. A write that is Owner only checks the session and the role again inside its transaction, so an Owner who signs out, is removed, loses the role or gets a new set-up link while the request runs writes nothing.
- Origin check: on every method, before any other check but the host, a request whose `Origin` is not the console, or whose `Sec-Fetch-Site` is not `same-origin` or `none`, answers 403 `E-110007`. The web back office is another origin, so it is refused here, and the console is refused on every path outside `/platform`. A read is checked as well, because it moves `idleExpiresAt`: the browser sends the cookie of the console with a request from any host of the same site, so a page there could keep the session of an unattended computer alive.
- CSRF: an unsafe request with `platformSession` must carry `x-csrf-token` equal to `csrfToken`, or it answers 403 `E-110007`.
- Rate limit: `createPlatformSession`, `startPlatformSetup` and `completePlatformSetup` share 20 requests in 10 minutes for one client address, counted as in `auth.md`, "Operations". Over that they answer 429 `rate_limited`, before the body is read. The operations that send a set-up link have a limit of their own ("Set-up link").
- The state of a shop limits nothing for Lumio staff, except in the three operations that extend and suspend a shop.
- Tag: `platform`, for all of them.
- Audit: a write that changes something records its entry in the same transaction. A write that changes nothing records none. `startPlatformSetup` records none either, because nobody's access changes before `completePlatformSetup`.

### createPlatformSession

- Method and path: `POST /platform/auth/sign-in`
- Security: none.
- Request: body `PlatformSessionCreate`.
- Response: 200, `result` is `PlatformSession`, with the `platformSession` cookie in `Set-Cookie`.
- Errors: 401 `E-700001`. 403 `E-110007`. 429 `E-110009`.
- Rules: an unknown email, a wrong password, a wrong code, a used code, a locked account and an account whose set-up is not finished all give the same `E-700001`, so a client cannot tell which part was wrong. A failure counts towards the lock only when the password or the code was right. Five such failures lock the account for 15 minutes. A complete sign-in, the end of a lock and a new set-up link start the count again, and a right password alone does not. A request with both wrong counts nothing, so somebody who knows only the email locks nobody out. While it is locked, even the right password and code fail and the lock is not extended. A lock does not end a session that is already running. A new set-up link lifts it. Each sign-in makes a new token.
- Status: Decided for the second factor. Settled by the session on 23 December 2026 for the rest.

### getPlatformSession

- Method and path: `GET /platform/auth/get-session`
- Security: `platformSession`.
- Request: no parameters.
- Response: 200, `result` is `PlatformSession`.
- Errors: none besides the shared 401 and 403.
- Rules: it moves `idleExpiresAt` like any request.
- Status: Settled by the session on 23 December 2026.

### deletePlatformSession

- Method and path: `POST /platform/auth/sign-out`
- Security: `platformSession` and `csrf`.
- Request: no body.
- Response: 200 with no `result`, and the cookie is cleared.
- Errors: none besides the shared 401 and 403.
- Rules: it ends this session only. Another browser of the same person stays signed in.
- Status: Decided that staff can sign out (PRD, section 6). Settled by the session on 23 December 2026 for the shape.

### startPlatformSetup

- Method and path: `POST /platform/auth/setup/start`
- Security: none. The token is the credential.
- Request: body `PlatformSetupStart`.
- Response: 200, `result` is `PlatformSetup`.
- Errors: 400 `E-700002` `token`.
- Rules: every call makes a new `secret` for the link, and the one before it is worth nothing. So only the page that was opened last can finish, and somebody who opened the link earlier keeps no second factor. After a reload the person scans again. Nothing else changes. It is a POST, so the token is in no URL and no log.
- Status: Settled by the session on 23 December 2026.

### completePlatformSetup

- Method and path: `POST /platform/auth/setup`
- Security: none. The token is the credential.
- Request: body `PlatformSetupComplete`.
- Response: 200, `result` is `PlatformSetupResult`. It signs nobody in.
- Errors: 400 `E-700002` `token`. 400 `E-110002` `password`. 400 `E-700003` `code`. 429 `E-110009`.
- Rules: it stores the password, the second factor and ten new recovery codes together, and the link is used up. A wrong code leaves the link as it is, so the person tries again. The accepted code counts as used, so the first sign-in needs the next one. A repeat after a success answers `E-700002`. When the first answer was lost, the person can sign in but never saw the recovery codes, and the Owner sends a new link.
- Status: Settled by the session on 23 December 2026.

### listPlatformStaff

- Method and path: `GET /platform/staff`
- Permission: Owner role only.
- Request: query `page`, `pageSize`, `roleId` (uuid).
- Response: 200, `result` is an array of `PlatformStaff`, offset paging.
- Rules: ordered by name, ignoring letter case, then by `id`. `roleId` keeps the people with that role, which shows who holds a role that cannot be deleted. An unknown `roleId` gives an empty list.
- Status: Decided that only the Owner manages staff. Settled by the session on 23 December 2026 for the shape.

### createPlatformStaff

- Method and path: `POST /platform/staff`
- Permission: Owner role only.
- Request: body `PlatformStaffCreate`.
- Response: 201, `result` is `PlatformStaff`. 200 on a repeat of the same `id` and body.
- Errors: 400 `E-110001` `email`. 409 `E-700006` `email`. 409 `id_conflict`. 429 `rate_limited`. An unknown `roleId` is `invalid_body` on `roleId`.
- Rules: it creates the staff member and sends the set-up link to the address. A repeat sends no email. The answer does not say whether the email arrived: when it did not, `createPlatformSetupLink` sends another. After a 200 the first email may never have gone out, so the console offers that call. The `id` of a person who was removed stays used and answers `id_conflict`, so a late repeat lets nobody in again. The limit is under "Set-up link".
- Status: Decided that only the Owner invites staff. Settled by the session on 23 December 2026 for the shape.

### updatePlatformStaff

- Method and path: `PATCH /platform/staff/{staffId}`
- Permission: Owner role only.
- Request: body `PlatformStaffUpdate`.
- Response: 200, `result` is `PlatformStaff`.
- Errors: 404 `E-700004`. 409 `E-700005`. An unknown `roleId` is `invalid_body` on `roleId`.
- Rules: a new role applies at the next request of the person. Taking the Owner role from the last Owner is `E-700005`.
- Status: Decided (PRD, story 2). Settled by the session on 23 December 2026 for the shape.

### deletePlatformStaff

- Method and path: `DELETE /platform/staff/{staffId}`
- Permission: Owner role only.
- Request: no body.
- Response: 200 with no `result`.
- Errors: 404 `E-700004`. 409 `E-700005`.
- Rules: it removes the account with its password, second factor, recovery codes, set-up link and sessions, so the next request of the person is 401 `E-110006`. The log keeps the name and the id. The same email can be invited again and is then a new account. An Owner can remove themself when another Owner is left.
- Status: Decided (PRD, story 2). Settled by the session on 23 December 2026 for the shape.

### createPlatformSetupLink

- Method and path: `POST /platform/staff/{staffId}/setup-link`
- Permission: Owner role only.
- Request: no body.
- Response: 200, `result` is `PlatformStaff` with the new `setupLinkExpiresAt`.
- Errors: 404 `E-700004`. 409 `E-700005`. 429 `rate_limited`.
- Rules: see "Set-up link". It is for an invitation that ended, a lost password and a lost phone. The person has no access from this moment until they finish the set-up, so the console reads the person again right before it sends, and when `hasAccess` is true then, it says so and asks for a confirmation. It never repeats the call by itself after a lost answer: no `id` marks a repeat, and the person may have finished the set-up in between. The link goes only to the email address and is in no response.
- Status: Settled by the session on 23 December 2026.

### listPlatformRoles

- Method and path: `GET /platform/roles`
- Permission: Owner role only.
- Request: query `page`, `pageSize`.
- Response: 200, `result` is an array of `PlatformRole`, offset paging.
- Rules: ordered by name, ignoring letter case, then by `id`. The Owner role is in the list.
- Status: Decided that only the Owner manages roles. Settled by the session on 23 December 2026 for the shape.

### createPlatformRole

- Method and path: `POST /platform/roles`
- Permission: Owner role only.
- Request: body `PlatformRoleCreate`.
- Response: 201, `result` is `PlatformRole`. 200 on a repeat of the same `id` and body.
- Errors: 409 `E-700008` `name`. 409 `id_conflict`. A name that is not in the permission list, an Owner-only power included, and a name given twice are `invalid_body` on `permissions.<n>`.
- Status: Decided (PRD, story 3). Settled by the session on 23 December 2026 for the shape.

### updatePlatformRole

- Method and path: `PATCH /platform/roles/{roleId}`
- Permission: Owner role only.
- Request: body `PlatformRoleUpdate`.
- Response: 200, `result` is `PlatformRole`.
- Errors: 404 `E-700007`. 403 `E-700010` the Owner role. 409 `E-700018` `shownPermissions`. 409 `E-700008` `name`. The names in `permissions` as in `createPlatformRole`.
- Rules: the change applies to everyone with the role at their next request. When `permissions` would change the role and `shownPermissions` is not the list that it has now, another Owner changed it in between: the answer is `E-700018` and nothing is written. The console then reads the role again, shows its permissions and asks again. A repeat after a lost answer changes nothing and is never refused for it. Without `shownPermissions` the last change wins, and so it does for `name`.
- Status: Decided (PRD, story 3). Settled by the session on 23 December 2026 for the shape, and on 25 December 2026 for `shownPermissions` (LUM-229).

### deletePlatformRole

- Method and path: `DELETE /platform/roles/{roleId}`
- Permission: Owner role only.
- Request: no body.
- Response: 200 with no `result`.
- Errors: 404 `E-700007`. 403 `E-700010` the Owner role. 409 `E-700009` a staff member still has it.
- Rules: on `E-700009` the console lists who has the role with `listPlatformStaff` and `roleId`.
- Status: Decided (PRD, story 3). Settled by the session on 23 December 2026 for the shape.

### listPlatformTenants

- Method and path: `GET /platform/tenants`
- Permission: none besides the sign-in.
- Request: query `search`, `state`, `page`, `pageSize`, `sort` (`name`, `-name`, `createdAt`, `-createdAt`, default `name`).
- Response: 200, `result` is an array of `PlatformTenant`, offset paging.
- Rules: `search` is a part of the name of the shop or of the number of one of its invoices, in any letter case, and `%` and `_` mean themselves. An empty `search` is no filter. A staff member without `invoices.view` can search by an invoice number too. It tells them which shop has the number and nothing else of the invoice: no amount, no date, no state. The numbers come from one sequence, so an exact match would hide nothing more (assessment). `state` is a `SubscriptionState` (`billing.md`) or `suspended`, at the time of the request. A suspended shop is in `suspended` only, whatever its dates give. The filters combine with and. A deleted tenant is not listed.
- Status: Decided (PRD, story 4). Settled by the session on 23 December 2026 for the shape, and on 25 December 2026 for `state` (LUM-357, not built yet).

### getPlatformTenant

- Method and path: `GET /platform/tenants/{tenantId}`
- Permission: none besides the sign-in.
- Request: no parameters.
- Response: 200, `result` is `PlatformTenantDetail`.
- Errors: 404 `E-700011`.
- Status: Decided (PRD, story 4). Settled by the session on 23 December 2026 for the shape.

### extendPlatformTenant

- Method and path: `POST /platform/tenants/{tenantId}/extend`
- Permission: `invoices.view` and `tenants.extend`.
- Request: body `PlatformTenantExtend`.
- Response: 200, `result` is `PlatformTenantDetail` with the new end.
- Errors, in the order of the checks: 404 `E-700011`. 409 `E-700023` suspended. 409 `E-700019` nothing to extend. 409 `E-700020` `stateEndsAt`. 403 `E-700021` extended before. 403 `E-700022` `days`. 409 `E-700025` `days`.
- Rules: it moves the end of the unpaid trial or of the grace period that runs now. What moves with it, and the last end of a grace period, is in `billing.md`, "Extension and suspension". A role with the permission extends a shop once, by up to 30 days on a trial or 14 on a grace period. Any earlier extension of the shop counts, of either kind and by anybody. The Owner role extends again and by more days. The session and the role are checked again inside the transaction. `stateEndsAt` guards against two people who extend at the same time, and a repeat after a lost answer adds nothing: it answers `E-700020`, and the console then reads the shop again. `E-700025` is for a new end that is not before `graceEndsBefore`.
- Status: Settled by the session on 25 December 2026 (LUM-357). Not built yet.

### suspendPlatformTenant

- Method and path: `POST /platform/tenants/{tenantId}/suspend`
- Permission: Owner role only.
- Request: body `PlatformTenantSuspend`.
- Response: 200, `result` is `PlatformTenantDetail` with `suspension`.
- Errors: 404 `E-700011`. 409 `E-700023` already suspended.
- Rules: a shop can be suspended in every state. What it means for the shop is in `billing.md`, "Extension and suspension". After `E-700023` the console reads the shop again, because the first answer may have been lost. A repeat that comes after another Owner ended the suspension starts a new one. That is accepted: an Owner can end it again, and the log shows both.
- Status: Settled by the session on 25 December 2026 (LUM-357). Not built yet.

### unsuspendPlatformTenant

- Method and path: `POST /platform/tenants/{tenantId}/unsuspend`
- Permission: Owner role only.
- Request: body `PlatformTenantUnsuspend`.
- Response: 200, `result` is `PlatformTenantDetail` with `suspension` `null`.
- Errors: 404 `E-700011`. 409 `E-700024` not suspended, or another suspension than `suspendedAt`.
- Rules: `suspendedAt` keeps an old dialog from ending a newer suspension that the person never saw. After `E-700024` the console reads the shop again. The shop can still be unable to sell, when its dates give `read_only`. The console says so before the person confirms.
- Status: Settled by the session on 25 December 2026 (LUM-357). Not built yet.

### listPlatformInvoices

- Method and path: `GET /platform/invoices`
- Permission: `invoices.view`.
- Request: query `status` (`InvoiceStatus`), `search`, `tenantId` (uuid), `page`, `pageSize`, `sort` (`dueAt`, `-dueAt`, `paidAt`, `-paidAt`, default `dueAt`).
- Response: 200, `result` is an array of `PlatformInvoice`, offset paging.
- Rules: the earliest due date is first unless `sort` says otherwise. Invoices with the same value come in the order of `id`, as many payments have the same `paidAt`, midnight in WIB of the transfer date. By `paidAt` the open invoices are last in both directions. `status=open` is the list of unpaid invoices. `search` is a part of the number, of the name of the shop now, or of `buyerName`, as in `listPlatformTenants`. The filters combine with and. An unknown `tenantId` gives an empty list. The invoices of a deleted tenant are not listed (`billing.md`, "Data retention").
- Status: Decided (PRD, story 5). Settled by the session on 23 December 2026 for the shape.

### getPlatformInvoice

- Method and path: `GET /platform/invoices/{invoiceId}`
- Permission: `invoices.view`.
- Request: no parameters.
- Response: 200, `result` is `PlatformInvoice`.
- Errors: 404 `E-700012`.
- Rules: the console reads the invoice again when the dialog to mark it paid opens, and after `E-700014`.
- Status: Settled by the session on 23 December 2026.

### markPlatformInvoicePaid

- Method and path: `POST /platform/invoices/{invoiceId}/mark-paid`
- Permission: `invoices.view` and `invoices.mark-paid`.
- Request: body `PlatformInvoiceMarkPaid`.
- Response: 200, `result` is the `PlatformInvoice`, now `paid`.
- Errors, in the order of the checks: 404 `E-700012`. 409 `E-700013` already paid. 409 `E-700014` `total`. 400 `E-700015` `paidOn`. 400 `E-700016` `paidOn`. 409 `E-700017`. A date that does not exist is `invalid_body` on `paidOn`.
- Rules: the rules of `billing.md`, "Mark invoice paid", apply unchanged, and the server runs the same function as `lumio-admin mark-invoice-paid`. Paid is final. `total` must be the total of the invoice now: an open invoice can change its total under the same number, so the console shows shop, number and total, sends that total, and on `E-700014` reads the invoice again and shows the new one. An amount received that is not the total is settled with the shop first: there is no partial payment. A repeat after a lost answer is `E-700013` and changes nothing.
- Status: Decided (PRD, story 6). Settled by the session on 23 December 2026 for the shape.

### listPlatformAuditEntries

- Method and path: `GET /platform/audit-entries`
- Permission: `invoices.view` and `audit.view`.
- Request: query `cursor`, `limit`, `from` (inclusive, date-time), `to` (exclusive, date-time), `actorStaffId` (uuid), `tenantId` (uuid), `action`.
- Response: 200, `result` is an array of `PlatformAuditEntry`, cursor paging.
- Rules: newest first, by `at` and then `id`. There is no `sort`. Each filter but `from` and `to` is an exact match and the filters combine with and. `listPlatformAuditActors` gives the values of `actorStaffId`. An entry with the action `staff.sign_in_failed` is listed only for a caller with the Owner role. For any other role the list is as if there were no such entry: `meta` does not show it, and `action=staff.sign_in_failed` gives an empty page and no refusal. No operation changes or deletes an entry.
- Status: Decided (PRD, story 7). Settled by the session on 23 December 2026 for the shape, on 24 December 2026 for the failed sign-ins, and on 25 December 2026 for `from` and `to` (LUM-349).

### listPlatformAuditActors

- Method and path: `GET /platform/audit-actors`
- Permission: `invoices.view` and `audit.view`, as for the log.
- Request: query `page`, `pageSize`.
- Response: 200, `result` is an array of `PlatformAuditActor`, offset paging.
- Rules: each account that has an entry in the log is there once, a removed one included. Ordered by name, ignoring letter case, then by `staffId`. An entry whose `actorStaffId` is `null`, such as the one of a server command, adds nobody.
- Status: Settled by the session on 24 December 2026.

### Second factor and recovery codes

- The code is TOTP (RFC 6238) with SHA-1, 6 digits and a step of 30 seconds, which every authenticator app reads. The code of the step before and of the step after the current one is accepted as well, for a clock that is off and for slow typing.
- A code signs in once. After it, that code and every older one are refused, so the next sign-in of the same person needs the next code, up to 30 seconds later.
- A recovery code stands in for the 6-digit code, with the password, and never works again. Sent with a wrong password it is not used up. It has 10 characters. Letter case, spaces and the hyphen do not matter, `I` and `L` are read as `1` and `O` as `0`.
- There are ten codes from each set-up. A person who runs out, or loses them, asks an Owner for a new set-up link.

### Set-up link

One link does everything that gives access: the first invitation, a lost password and a lost phone. No page of the console offers a reset, so a person without access asks an Owner.

- The link is `<console origin>/setup#token=<64 hex>`. The token is in the fragment, which a browser never sends in a request or in a `Referer`.
- It works once and for 24 hours. A person has at most one link: a new one ends the link before it.
- Making a link ends the sessions of the person at once and clears the password, the second factor, the recovery codes, the count of failures and the lock. A person has access or a link, never both.
- At most 30 links an hour go out by email for the whole service, counted by the entries `staff.create` and `staff.send_setup_link` of the log. Over that `createPlatformStaff` and `createPlatformSetupLink` answer 429 `rate_limited` and change nothing, so nobody loses access for a link that is not sent. A repeat of a create is not refused, because it sends nothing. An access that must end at once is ended with `deletePlatformStaff`, which has no limit.
- It is refused with `E-700005` for the last Owner who has finished the set-up, because nobody would be left to send another. That Owner uses the server command.
- An Owner checks by another way than email that the request comes from the person, because whoever reads the mailbox gets the access (assessment).

### First Owner and an Owner without access (server command, not an HTTP operation)

`lumio-admin owner-link --email <email> --name <name> --staff <name>` runs on the server. Afterwards the address has the Owner role and the name of `--name`, whether the account existed or not, no password and no second factor, and one new set-up link, which the command prints. `--staff` is the person who runs the command. It sends no email, needs no other Owner and is not refused for the last one. It records `staff.owner_link`.

### Audit actions

The entry shape is `PlatformAuditEntry`. `before` and `after` hold the changed fields only. In `staff.update` and `role.update`, `name` is the name before the change, so the entry names the person or the role as people knew it then.

| Action | Written by | `details` |
|---|---|---|
| `staff.sign_in` | `createPlatformSession` | `clientAddress`, `factor` (`totp` or `recovery_code`) |
| `staff.sign_in_failed`, listed only for the Owner role | `createPlatformSession`, for an account that exists, has finished the set-up and is not locked | `clientAddress`, `factor` (`password`, `code` or `both`, the part that was wrong) |
| `staff.sign_out` | `deletePlatformSession` | none |
| `staff.set_up` | `completePlatformSetup` | `clientAddress` |
| `staff.create` | `createPlatformStaff` | `staffId`, `name`, `email`, `roleId`, `roleName` |
| `staff.update` | `updatePlatformStaff` | `staffId`, `name`, `before` and `after` with `name`, `roleId`, `roleName` |
| `staff.delete` | `deletePlatformStaff` | `staffId`, `name`, `email`, `roleId`, `roleName` |
| `staff.send_setup_link` | `createPlatformSetupLink` | `staffId`, `name`, `email` |
| `staff.owner_link` | `lumio-admin owner-link` | `staffId`, `name`, `email` |
| `role.create` | `createPlatformRole` | `roleId`, `name`, `permissions` |
| `role.update` | `updatePlatformRole` | `roleId`, `name`, `before` and `after` with `name`, `permissions` |
| `role.delete` | `deletePlatformRole` | `roleId`, `name`, `permissions` |
| `invoice.mark_paid` | `markPlatformInvoicePaid` and `lumio-admin mark-invoice-paid` | `total`, `paidOn`, `reference`, which is null when none was entered. None in an entry written before the console existed |
| `tenant.extend` | `extendPlatformTenant` | `state` (`trial` or `grace`), `days`, `endsAt` (the new end), `reason` |
| `tenant.suspend` | `suspendPlatformTenant` | `reason` |
| `tenant.unsuspend` | `unsuspendPlatformTenant` | `reason` |
| `tenant.deleted` | the job that deletes a lapsed tenant (`billing.md`, "Data retention") | none |

`clientAddress` is the address the rate limit uses: an IPv4 address, or the /48 of an IPv6 address. A sign-in with an email that no staff member has writes no entry, because the email may be anybody's. Neither does one with a password that breaks the rule of `auth.md`, because it cannot be right. When both parts were wrong, at most five entries are written for one person in 15 minutes, because anybody who knows the email can send such requests. The reason of a payment is its transfer reference. A change of staff or roles holds no reason.

An entry goes 3 years after its `at`, by an hourly job. No other way to delete or change one exists: the database role of the console can read and add entries only.

### Error codes for block 70

- `E-700001`: status 401. The email, the password or the code is wrong, or the account is locked.
- `E-700002`: status 400, field `token`. The set-up link is malformed, unknown, used, replaced or past its 24 hours.
- `E-700003`: status 400, field `code`. The code does not belong to the latest secret of this link, or its 30 seconds are over.
- `E-700004`: status 404. Staff member not found.
- `E-700005`: status 409. The change would leave the console without an Owner who has finished the set-up.
- `E-700006`: status 409, field `email`. A staff member with this email exists.
- `E-700007`: status 404. Role not found.
- `E-700008`: status 409, field `name`. A role with this name exists.
- `E-700009`: status 409. A staff member has the role.
- `E-700010`: status 403. The Owner role cannot be changed or deleted.
- `E-700011`: status 404. Tenant not found.
- `E-700012`: status 404. Invoice not found.
- `E-700013`: status 409. The invoice is already paid.
- `E-700014`: status 409, field `total`. The total of the invoice is not the total that was sent.
- `E-700015`: status 400, field `paidOn`. The date is after today in WIB.
- `E-700016`: status 400, field `paidOn`. The date is before the invoice was issued.
- `E-700017`: status 409. The date gives a period that has already ended (`billing.md`, "Mark invoice paid").
- `E-700018`: status 409, field `shownPermissions`. The permissions of the role are not the ones that were sent as shown.
- `E-700019`: status 409. Neither an unpaid trial nor a grace period runs, so there is nothing to extend.
- `E-700020`: status 409, field `stateEndsAt`. The trial or the grace period does not end at the instant that was sent.
- `E-700021`: status 403. The shop was extended before, and only the Owner role extends it again.
- `E-700022`: status 403, field `days`. More days than a role may give (`extendPlatformTenant`). Only the Owner role gives more.
- `E-700023`: status 409. The shop is suspended.
- `E-700024`: status 409. The shop is not suspended, or its suspension is not the one that was sent.
- `E-700025`: status 409, field `days`. The grace period would end too late for the shop to pay its invoice.

### Settled by the session on 23 December 2026

The points below are the session's choices, so the owner can overturn them.

- Session: 30 minutes idle and 8 hours at most, shorter than the 12 hours of the back office, because one account reaches every shop (assessment).
- Lock: five failures and 15 minutes, as in `auth.md`, with one count for both factors. Unlike there, a failure counts only when one of the two was right. Otherwise anybody who knows the email of the only Owner could keep the console closed. A guessed code is right three times in a million. A person who knows the password can try 480 codes a day, which hits one of the three valid codes with a chance of about 0.14 % a day (assessment).
- The set-up link lasts 24 hours and not the 7 days of a tenant invitation, because it also replaces a second factor. Ten recovery codes.
- The secret of the second factor is stored nowhere. The API works it out from a random value in the database and a key that only the settings of the server hold, so a copy of the database or a backup gives no code. When the key is lost or changed, everybody needs a new set-up link.
- After a restore of the database nobody of the staff has access, because the restore brings back the people who were removed after the restore point. `db/after_restore.sql` ends every password, second factor, recovery code, session and set-up link. The owner starts again with the server command, removes those people again, checks the roles and sends the others a new link.
- The budget of 20 requests in 10 minutes for the routes without a credential is apart from the budgets of the tenant routes, so a shop behind the same address cannot use it up.
- The emails with a set-up link have a budget of their own, 30 an hour for the whole service, so the invitations of shops cannot use it up.
- The detail of a shop is one shape for every role and holds no invoice, so no field comes and goes with the role. The log holds the totals of payments, so it needs `invoices.view` as well.
- The console host is checked in the API and not only in the proxy, so a mistake in the proxy cannot open these paths on the API host or on the host of the web back office.
- The name in the log is the name at the time of the action. Removing a person deletes the account and not the entries.
- A change of staff or roles holds no written reason in slice 1, although the PRD, story 7, AC1 lists one: the entry already shows who, when and what changed, and nobody has to explain it to a shop.
- An Owner cannot see or choose the password, the secret or the link of a colleague. An Owner who takes over the mailbox of a colleague can still set the account up, and the log shows `staff.send_setup_link`.

### Settled by the session on 24 December 2026

The designer of the console asked for the first point below, and reviews found the other two. The owner can overturn all three.

- `listPlatformAuditActors` fills the filter of the log by person. The ids came only from `listPlatformStaff`, which only an Owner may call and which leaves out removed people. It gives no email and no role, because it is there to pick a person and not to manage one.
- Only the Owner role sees the failed sign-ins in the log. With them, a staff member who may read the log could guess the password of a colleague. A sign-in with a guess and a wrong code always writes an entry when the guess is right, and writes none after five wrong ones in 15 minutes. To leave out only `factor` is not enough, because the entry itself is the answer. An Owner still sees them, because somebody has to learn that a password is known. `listPlatformAuditActors` leaves nobody out for it. An account whose other entries are older than 3 years can be there for a failed sign-in alone, and that does not say whether the password was right.
- The origin check covers reads under `/platform` as well, and not only writes as on the tenant routes. "Operations" says why.

The points below come from the build of the staff operations. They are the session's choices, so the owner can overturn them as well.

- `PlatformStaff` has `hasAccess`. After a restore of the database nobody has access and nobody has a link, so the console cannot tell from an empty `setupLinkExpiresAt` who can sign in.
- `staff.update` and `role.update` log the old name in `name`. A new name is in `after`.
- A set-up link over the 30 an hour is refused with 429 and not dropped in silence as other emails are: the caller is an Owner who sees every email address, and a dropped link would have ended an access for nothing.
- The `id` of a removed staff member stays used, because the log knows a person by it.

## Open questions

- The legal view on keeping the log for 3 years (PRD, section 9) is an input of the owner (`../open-questions.md`, "Inputs only the owner has"). The build does not wait for it, the launch does.
