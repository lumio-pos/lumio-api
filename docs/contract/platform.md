# Platform console contract draft

Slice 1 of the platform console, for the staff of Lumio, and from slice 2 extending and suspending a shop. Built: the tables, `lumio-admin owner-link` with its entry in the log, the purge of the log after 3 years, the end of all access after a restore, the host of the console, and the operations `createPlatformSession`, `startPlatformEmailSignIn`, `confirmPlatformEmailSignIn`, `completePlatformSignIn`, `getPlatformSession`, `deletePlatformSession`, `startPlatformSetup`, `completePlatformSetup`, `listPlatformTenants`, `getPlatformTenant`, `listPlatformInvoices`, `getPlatformInvoice`, `markPlatformInvoicePaid`, `listPlatformStaff`, `createPlatformStaff`, `updatePlatformStaff`, `deletePlatformStaff`, `createPlatformSetupLink`, `listPlatformRoles`, `createPlatformRole`, `updatePlatformRole`, `deletePlatformRole`, `listPlatformAuditEntries` and `listPlatformAuditActors`, with the emails that hold a set-up link or a sign-in code. Not built yet (LUM-357): `extendPlatformTenant`, `suspendPlatformTenant`, `unsuspendPlatformTenant` and everything below that names an extension or a suspension, with the codes `E-700019` to `E-700025` and the filter `state` of `listPlatformTenants`. Not built yet either (LUM-361): passkeys, Google, Apple and the end of the password, which have a section of their own, with the codes `E-700027` to `E-700032`. Paths follow `conventions.md`, "Path prefix". It follows the PRD "Platform console". Error codes use block `70`.

## Scope

- Lumio staff sign in to the console at `console.lumiopos.com`, manage staff and roles, find a shop, see invoices, mark an invoice paid and read the log of what staff did. Basis: owner decision of 23 December 2026.
- The PRD says shop where this API says `tenant`. "Staff" in this file is the staff of Lumio, never the staff of a tenant (`staff.md`). "Owner" is the built-in role of the console, never the Owner role of a tenant (`roles.md`).
- Staff accounts are separate from tenant accounts, and there is no sign-up. One email may have both, and nothing of one works in the other. Basis: owner decision of 23 December 2026.
- Every staff member signs in with two factors, whatever the role. Basis: owner decision of 23 December 2026. The first is a password or a code by email. The second factor is a 6-digit code from an authenticator app, with recovery codes. Basis: team choice in the PRD, section 13, question 8. The owner decided on 25 December 2026 that the password goes ("Sign-in without a password"). Until then both ways work.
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
| `platformSession` | Cookie `__Host-lumio_console`, set by `createPlatformSession`, `completePlatformSignIn` and `completePlatformSetup` with `Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict`. It holds an opaque token of 64 lowercase hex characters. | The console. |
| `platformSignIn` | Cookie `__Host-lumio_console_sign_in`, set by `confirmPlatformEmailSignIn` with `Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Strict`. It holds an opaque token of 64 lowercase hex characters and is worth only the second step ("The state between the two steps"). | The console, for `completePlatformSignIn`. |
| `csrf` | Header `x-csrf-token`, holding `csrfToken` of the `PlatformSession`. Required with `platformSession` on every unsafe method (POST, PATCH, DELETE). | The console. |

Each token is stored only as a hash. The cookie of a tenant user, a bearer token of the owner app and a device credential are not read on these paths and answer 401 `E-110006`. The cookies of the console are not read on any other path.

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

The signed-in staff member. `createPlatformSession`, `completePlatformSignIn` and `getPlatformSession` return it as `result`.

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

### PlatformEmailSignInStart (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `email` | string | required | | Any letter case. A value that cannot be an email gets the same 200. |

### PlatformEmailSignInConfirm (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `email` | string | required | | Any letter case. |
| `code` | string | required | | The code of the email. |

Bad and absent values are answered as in `PlatformSessionCreate`, here and in `PlatformSignInComplete`.

### PlatformSignInStep

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `hasAuthenticator` | boolean | required | read-only | True when the person can use an authenticator app as the second step. |
| `hasPasskey` | boolean | required | read-only | True when the person can use a passkey. Always `false` until passkeys are built. |
| `expiresAt` | string, date-time | required | read-only | When the pending sign-in ends. |

### PlatformSignInComplete (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `code` | string | required | | The 6-digit code of the authenticator app, or a recovery code. |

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
| `password` | string | optional, nullable | 8 to 128 characters | A password for `createPlatformSession`, under the rule of `auth.md`. Without one the person signs in with an email code. `null` counts as absent. |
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
| `hasAccess` | boolean | required | read-only | True when the person has finished the set-up, so has an authenticator app, and can sign in. A password is not needed for it. |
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
- Rate limit: `createPlatformSession`, `startPlatformEmailSignIn`, `confirmPlatformEmailSignIn`, `completePlatformSignIn`, `startPlatformSetup` and `completePlatformSetup` share 60 requests in 10 minutes for one client address, counted as in `auth.md`, "Operations". Over that they answer 429 `rate_limited`, before the body is read. The operations that send a set-up link have a limit of their own ("Set-up link").
- The state of a shop limits nothing for Lumio staff, except in the three operations that extend and suspend a shop.
- Tag: `platform`, for all of them.
- Audit: a write that changes something records its entry in the same transaction. A write that changes nothing records none. `startPlatformSetup` records none either, because nobody's access changes before `completePlatformSetup`.

### createPlatformSession

- Method and path: `POST /platform/auth/sign-in`
- Security: none.
- Request: body `PlatformSessionCreate`.
- Response: 200, `result` is `PlatformSession`, with the `platformSession` cookie in `Set-Cookie`. The cookie `platformSignIn` is cleared.
- Errors: 401 `E-700001`. 403 `E-110007`. 429 `E-110009`.
- Rules: an unknown email, a wrong password, a wrong code, a used code, a locked account, an account without a password and an account whose set-up is not finished all give the same `E-700001`, so a client cannot tell which part was wrong. A failure counts towards the lock only when the password or the code was right. Five such failures lock the account for 15 minutes, counted together with those of `completePlatformSignIn`. A complete sign-in, the end of a lock and a new set-up link start the count again, and a right password alone does not. A request with both wrong counts nothing, so somebody who knows only the email locks nobody out. While it is locked, even the right password and code fail and the lock is not extended. A lock does not end a session that is already running. A new set-up link lifts it. Each sign-in makes a new token.
- Status: Decided for the second factor. Settled by the session on 23 December 2026 for the rest.

### startPlatformEmailSignIn

- Method and path: `POST /platform/auth/sign-in/email/start`
- Security: none.
- Request: body `PlatformEmailSignInStart`.
- Response: 200 with no `result`, always the same.
- Errors: none besides the shared ones. 429 `rate_limited`.
- Rules: see "Email code".
- Status: Settled by the session on 25 December 2026.

### confirmPlatformEmailSignIn

- Method and path: `POST /platform/auth/sign-in/email`
- Security: none.
- Request: body `PlatformEmailSignInConfirm`.
- Response: 200, `result` is `PlatformSignInStep`, with the `platformSignIn` cookie in `Set-Cookie`.
- Errors: 401 `E-700001`. 429 `rate_limited`.
- Rules: see "Email code" and "The state between the two steps". It starts no session.
- Status: Settled by the session on 25 December 2026.

### completePlatformSignIn

- Method and path: `POST /platform/auth/sign-in/second-step`
- Security: `platformSignIn`.
- Request: body `PlatformSignInComplete`.
- Response: 200, `result` is `PlatformSession`, with the `platformSession` cookie in `Set-Cookie`. The cookie `platformSignIn` is cleared.
- Errors: 401 `E-700026`. 401 `E-700001`. 429 `rate_limited`.
- Rules: `E-700026` sends the console back to its first page. `E-700001` lets the person try again where they are. A wrong code counts towards the lock of `createPlatformSession`, with the same count and the same rules: five lock the account for 15 minutes. While the account is locked it refuses even a right code with `E-700001`, and the lock is not extended. The first step still works. The person must still have access, looked at under the lock of the staff row in the transaction that starts the session.
- Status: Settled by the session on 25 December 2026.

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
- Response: 200, `result` is `PlatformSetupResult`, with the `platformSession` cookie in `Set-Cookie`. The cookie `platformSignIn` is cleared. The result does not hold the session: the console calls `getPlatformSession` after it has shown the recovery codes.
- Errors: 400 `E-700002` `token`. 400 `E-110002` `password`. 400 `E-700003` `code`. 429 `E-110009`.
- Rules: it checks the token, then `password` when it is there, then `code`. It stores the second factor, ten new recovery codes and the password, if any, together, starts a session, and the link is used up. The link and the new factor are worth as much as an email code and the factor. Without this rule an Owner could not get in with `owner-link` while no email arrives. A wrong code leaves the link as it is, so the person tries again. The accepted code counts as used, so a sign-in right after it needs the next one. A repeat after a success answers `E-700002`. When the first answer was lost, the person has access but never saw the recovery codes, and the Owner sends a new link.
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
- Rules: it removes the account with its password, second factor, recovery codes, set-up link, email codes, pending sign-ins and sessions, so the next request of the person is 401 `E-110006`. The log keeps the name and the id. The same email can be invited again and is then a new account. An Owner can remove themself when another Owner is left.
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
- A recovery code stands in for the 6-digit code, after an email code or with the password, and never works again. Sent with a wrong password it is not used up. It has 10 characters. Letter case, spaces and the hyphen do not matter, `I` and `L` are read as `1` and `O` as `0`.
- There are ten codes from each set-up. A person who runs out, or loses them, asks an Owner for a new set-up link.

### Email code

- The code has 10 characters. It is read like a recovery code ("Second factor and recovery codes"), but shown as `XXX-XXXX-XXX`, so that nobody takes one for the other in the second step. It lives 10 minutes and works once. Only a hash under `LUMIO_CONSOLE_KEY` is stored. The email holds the code and no link.
- It is not the 6 digits of `auth.md`, and this choice carries the next rules. A code of 6 digits needs a limit on wrong tries, and whoever knows the address of the only Owner could use up the tries within minutes, again and again. A code of 50 random bits cannot be guessed in 10 minutes (assessment), so a wrong one counts nothing and ends nothing.
- `startPlatformEmailSignIn` always answers the same 200. Somebody with access gets a code by email, unless a code that still works is younger than 5 minutes. Then nothing is sent, and the code in the mailbox still works for at least 5 minutes. One person gets at most 30 of these emails in 24 hours, counted from the rows of the codes, which are kept that long. Over that nothing is sent, the answer stays the same 200, and reaching the ceiling writes an `ERROR` line with the `staff_id`, which raises an alert. When the provider refuses an email with a 4xx or cannot be reached, its code no longer works and does not count towards the 30, and the next email to the person is possible after 1 minute. So an outage closes nothing for a day, and a stranger cannot make the API call the provider for one person more than once a minute. After a timeout the code stays good and the row counts as sent, because the email may have gone out. The connection has a timeout of its own, and one that is never made counts as not reached. Every other failure counts as a timeout, such as a 5xx or a connection that breaks after the request went out. The look at the earlier codes and the new row are one transaction under an advisory lock on the address in lowercase, taken for an unknown address too, so requests at the same time cannot pass the limits. An address of nobody, or of a person who has not finished the set-up, gets no email.
- So a stranger who knows an address can cause at most 12 emails an hour and 30 a day to it. Below the ceiling the person always has a code that works, because a newer code does not end an older one before its 10 minutes. At the ceiling a stranger has closed the way by email, and can keep it closed by using up every place that gets free. The ways in are then the password, for a person who has one, a new set-up link or `owner-link`. A new link deletes the codes of the person, so it starts the count again. A code that is used ends every other code of the person.
- These emails are in none of the pools of `auth.md`, because strangers could then use a pool up. The ceiling and the number of staff bound them. They do count towards the quota of the email provider, which the whole service shares, so that quota is checked before the console goes live.
- Nobody learns who works at Lumio. A known and an unknown address run the same statements, neither waits for the disk, and the email goes out after the answer. A wrong email code writes no entry in the log either. `confirmPlatformEmailSignIn` answers `E-700001` for a wrong code and for an unknown address alike.
- A code is not bound to the browser that asked for it. Otherwise every browser needs an email of its own, and the limit on emails could shut a person out again. Whoever has the code still needs the second step.
- Somebody who reads the mailbox of a person can lock the authenticator app of that person again and again, and can try 480 codes a day. That hits with a chance of about 0.14 % a day (assessment). The same holds for somebody who knows the password.

### The state between the two steps

- The API keeps it in one row of the database, the pending sign-in, and the browser holds only the cookie `__Host-lumio_console_sign_in` (scheme `platformSignIn`). The row holds the hash of the token, and who proved the first step and how.
- It ends 10 minutes after it was made. Nothing extends it. An hourly job deletes the rows that ended.
- It is no session. No operation outside the sign-in reads the cookie, and a pending sign-in is worth only the missing second step.
- **Not reused.** `completePlatformSignIn` deletes the row in the transaction that starts the session, under the lock of the staff row. Of two requests with one cookie the later one finds nothing. A sign-in with the password and a finished set-up only clear the cookie. A row they leave ends after its 10 minutes and is still worth only the second step.
- **Not fixed by an attacker.** Every first step that succeeds makes a new token, whatever cookie the request carried, and so does the session. `__Host-` keeps other hosts of the domain from setting the cookie. The origin check refuses a start or a confirm that another site sends.
- **Not carried to another person.** The row names the person from the first step on. `completePlatformSignIn` takes no email and no id, and checks the code of that person only.
- A new set-up link, `owner-link`, `deletePlatformStaff` and a restore delete the pending sign-ins and the email codes of the person. For a link the database does it itself, so it also holds after a rollback to a release that knows neither.
- A browser has one pending sign-in. All tabs share its cookie, so after a new first step in another tab, a code typed in the older tab is checked for the person of the newer sign-in.
- A new first step deletes the row that the cookie of the request names, in the same transaction.

### Set-up link

One link does everything that gives access: the first invitation, a lost password and a lost phone. No page of the console offers a reset, so a person without access asks an Owner.

- The link is `<console origin>/setup#token=<64 hex>`. The token is in the fragment, which a browser never sends in a request or in a `Referer`.
- It works once and for 24 hours. A person has at most one link: a new one ends the link before it.
- Making a link ends the sessions, the email codes and the pending sign-ins of the person at once and clears the password, the second factor, the recovery codes, the count of failures and the lock. A person has access or a link, never both.
- At most 30 links an hour go out by email for the whole service, counted by the entries `staff.create` and `staff.send_setup_link` of the log. Over that `createPlatformStaff` and `createPlatformSetupLink` answer 429 `rate_limited` and change nothing, so nobody loses access for a link that is not sent. A repeat of a create is not refused, because it sends nothing. An access that must end at once is ended with `deletePlatformStaff`, which has no limit.
- It is refused with `E-700005` for the last Owner who has finished the set-up, because nobody would be left to send another. That Owner uses the server command.
- An Owner checks by another way than email that the request comes from the person, because whoever reads the mailbox gets the access (assessment).

### First Owner and an Owner without access (server command, not an HTTP operation)

`lumio-admin owner-link --email <email> --name <name> --staff <name>` runs on the server. Afterwards the address has the Owner role and the name of `--name`, whether the account existed or not, no password and no second factor, and one new set-up link, which the command prints. The finished set-up starts a session, so this way needs no email. `--staff` is the person who runs the command. It sends no email, needs no other Owner and is not refused for the last one. It records `staff.owner_link`.

### Audit actions

The entry shape is `PlatformAuditEntry`. `before` and `after` hold the changed fields only. In `staff.update` and `role.update`, `name` is the name before the change, so the entry names the person or the role as people knew it then.

| Action | Written by | `details` |
|---|---|---|
| `staff.sign_in` | `createPlatformSession` and `completePlatformSignIn` | `clientAddress`, `factor` (`totp` or `recovery_code`), `firstStep` (`password` or `email`). An entry from before the email code has no `firstStep` |
| `staff.sign_in_failed`, listed only for the Owner role | `createPlatformSession`, for an account that exists, has a password, has finished the set-up and is not locked, and `completePlatformSignIn` for a wrong code, when the account is not locked | `clientAddress`, `factor` (`password`, `code` or `both`, the part that was wrong, and always `code` after an email code), `firstStep` as above |
| `staff.sign_out` | `deletePlatformSession` | none |
| `staff.set_up` | `completePlatformSetup` | `clientAddress`, `factor` (`totp`). It stands for the sign-in too |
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

`clientAddress` is the address the rate limit uses: an IPv4 address, or the /48 of an IPv6 address. A sign-in with an email that no staff member has writes no entry, because the email may be anybody's. A request for an email code and a wrong email code write none, because anybody can cause them. An entry `staff.sign_in_failed` with the `firstStep` `email` means that somebody had a right email code. Neither does one with a password that breaks the rule of `auth.md`, because it cannot be right. When both parts were wrong, at most five entries are written for one person in 15 minutes, because anybody who knows the email can send such requests. The reason of a payment is its transfer reference. A change of staff or roles holds no reason.

An entry goes 3 years after its `at`, by an hourly job. No other way to delete or change one exists: the database role of the console can read and add entries only.

### Error codes for block 70

- `E-700001`: status 401. The email, the password, the email code or the code is wrong, or the account is locked.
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

- `E-700026`: status 401. No sign-in is under way in this browser: it was never started, was finished or replaced, or is past its 10 minutes.

Not built yet (LUM-361):

- `E-700027`: status 409. The passkey is the only way in that the person has.
- `E-700028`: status 404. The signed-in person has no such passkey.
- `E-700029`: status 403. The session started more than 10 minutes ago. Sign in again to add or remove a passkey.
- `E-700030`: status 400, field `credential`, or `passkey` in `completePlatformSetup`. The new passkey cannot be checked: it does not answer the latest challenge, has no user verification, has a key of another algorithm, or is registered already.
- `E-700031`: status 409. The person has 10 passkeys.
- `E-700032`: status 503. Google did not answer, or answered with an error that is not about the code.

`E-700026` then also stands for a pending sign-in that has no first step yet, or that is not the one that the answer of Google belongs to. `E-700001` then also stands for a passkey that is unknown or not right, and a Google sign-in that is refused ("Google").

### Settled by the session on 23 December 2026

The points below are the session's choices, so the owner can overturn them.

- Session: 30 minutes idle and 8 hours at most, shorter than the 12 hours of the back office, because one account reaches every shop (assessment).
- Lock: five failures and 15 minutes, as in `auth.md`, with one count for both factors. Unlike there, a failure counts only when one of the two was right. Otherwise anybody who knows the email of the only Owner could keep the console closed. A guessed code is right three times in a million. A person who knows the password can try 480 codes a day, which hits one of the three valid codes with a chance of about 0.14 % a day (assessment).
- The set-up link lasts 24 hours and not the 7 days of a tenant invitation, because it also replaces a second factor. Ten recovery codes.
- The secret of the second factor is stored nowhere. The API works it out from a random value in the database and a key that only the settings of the server hold, so a copy of the database or a backup gives no code. When the key is lost or changed, everybody needs a new set-up link.
- After a restore of the database nobody of the staff has access, because the restore brings back the people who were removed after the restore point. `db/after_restore.sql` ends every password, second factor, recovery code, email code, pending sign-in, session and set-up link. The owner starts again with the server command, removes those people again, checks the roles and sends the others a new link.
- The budget of 60 requests in 10 minutes for the routes without a session is apart from the budgets of the tenant routes, so a shop behind the same address cannot use it up. It was 20 until the email code came, because a sign-in with one takes three requests and not one.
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

## Sign-in without a password (LUM-361, parts 2 to 5 not built yet)

Part 1, the email code with the authenticator app, is built, and its rules are in the sections above. Nothing else in this section is built. Until a part of it is built, the sections above say what the API does. The pull request that builds a part moves its rules there.

Decided by the owner on 25 December 2026:

- The console has no password and no "forgot password" line.
- A passkey alone is a complete sign-in, with no authenticator app.
- A code by email, Google and Apple are allowed as the first step. Each of them always needs a second step: an authenticator app or a passkey.
- Apple comes later. The order is left to the session: the email code with the authenticator app, then the passkey, then Google, then Apple.

Decided by the owner on 26 December 2026:

- The crate `webauthn-rs` checks the passkeys. No independent audit of it was found.
- No recovery code stands in for a lost passkey. The owner gets back in with `lumio-admin owner-link`, and other staff get a new set-up link.

What stays from 23 December 2026: no sign-up, the set-up link as invitation and as the way back, the recovery codes, `lumio-admin owner-link`, the session of 8 hours, the CSRF rule, the log, and the end of all access after a restore. Everything else in this section is settled by the session on 25 December 2026 (LUM-361), so the owner can overturn it.

### The ways in

| First step | Second step | Part |
|---|---|---|
| Passkey | none | 2 |
| Email code | code of the authenticator app, or a recovery code | 1 |
| Email code | passkey | 2 |
| Google | code of the authenticator app, a recovery code, or a passkey | 3 |
| Set-up link | the factor that the link sets up | 1 |

- A passkey as the second step is the same call as a passkey alone. It is a complete sign-in, and the session belongs to the person of the passkey, whoever took the first step. A first step of the same person goes into the log as `firstStep`, and one with Google is bound ("Google").
- From part 2 on a person "has access" when they have an authenticator app, a passkey or both, also for `hasAccess` and `E-700005`. Without access nobody signs in: `confirmPlatformEmailSignIn`, `confirmPlatformGoogleSignIn` and `completePlatformSignIn` ask for it under the lock of the staff row, in the transaction that writes the pending sign-in or the session, and answer `E-700001`. So a bound Google account alone is worth nothing.
- A recovery code stands in for the code of the authenticator app only, so it needs an email code or Google before it, and only a person with an authenticator app has any. The console shows the code field in the second step only when `hasAuthenticator` is true. For a person without the app `completePlatformSignIn` answers `E-700001` to every code, counts nothing and writes no entry in the log.

### The pending sign-in with a passkey or Google

These rules come on top of "The state between the two steps".

- The row also holds the secrets of a passkey or Google step that is under way. A challenge, and the nonce and the verifier of a Google start whose `state` fits, are taken out of the row before the answer is checked, so each is tried once. That holds for the challenge of a new passkey and of a set-up too, and taking it out is committed also when the answer is refused. `completePlatformPasskeySignIn` reads the passkey again under the lock of the staff row and answers `E-700001` when it is gone, because a removal or a new set-up link can come between the check of the signature and the session.
- After a new first step in another tab, a Google answer for the older one gets `E-700026`, because its `state` does not fit.
- `startPlatformPasskeySignIn` replaces no first step. When the cookie names a live pending sign-in with a first step, the challenge goes into that row, and the first step, its end and the cookie stay, so after a passkey dialog that was cancelled or failed, the code of the authenticator app still works. Otherwise it makes a new row and cookie.
- Whatever makes a new row deletes the row that the cookie of the request names, in the same transaction, so a late answer to an abandoned start gets `E-700026` and never reaches the signature counter.

### Operations of the parts that are not built

The rules of "Operations" above hold, with these differences. There is no CSRF token before there is a session. The origin check and `SameSite=Strict` do its work.

| Operation | Method and path | Security | Request | Result | Part |
|---|---|---|---|---|---|
| `startPlatformPasskeySignIn` | `POST /platform/auth/sign-in/passkey/start` | none | no body | `PlatformPasskeyRequest`, and the cookie `platformSignIn` when no live one has a first step | 2 |
| `completePlatformPasskeySignIn` | `POST /platform/auth/sign-in/passkey` | `platformSignIn` | `PlatformPasskeySignIn` | `PlatformSession` and its cookie | 2 |
| `listPlatformPasskeys` | `GET /platform/auth/passkeys` | `platformSession` | query `page`, `pageSize` | array of `PlatformPasskey`, offset paging, oldest first | 2 |
| `startPlatformPasskeyCreation` | `POST /platform/auth/passkeys/start` | `platformSession` and `csrf` | no body | `PlatformPasskeyCreation` | 2 |
| `createPlatformPasskey` | `POST /platform/auth/passkeys` | `platformSession` and `csrf` | `PlatformPasskeyCreate` | `PlatformPasskey` | 2 |
| `deletePlatformPasskey` | `DELETE /platform/auth/passkeys/{passkeyId}` | `platformSession` and `csrf` | no body | none | 2 |
| `startPlatformGoogleSignIn` | `POST /platform/auth/sign-in/google/start` | none | no body | `PlatformGoogleRequest` and the cookie `platformSignIn` | 3 |
| `confirmPlatformGoogleSignIn` | `POST /platform/auth/sign-in/google` | `platformSignIn` | `PlatformGoogleSignInConfirm` | `PlatformSignInStep` and a new cookie `platformSignIn` | 3 |

Each answers 200, and `createPlatformPasskey` 201, or 200 on a repeat of the same `id` and body. `completePlatformPasskeySignIn` also clears the cookie `platformSignIn`, as every operation that starts a session does.

Errors, besides the shared ones:

| Operation | Errors |
|---|---|
| `startPlatformPasskeySignIn` | none |
| `completePlatformPasskeySignIn` | 401 `E-700026`. 401 `E-700001` |
| `listPlatformPasskeys` | none |
| `startPlatformPasskeyCreation` | 403 `E-700029`. 409 `E-700031` |
| `createPlatformPasskey`, in the order of the checks | 409 `id_conflict`. 409 `E-700031`. 400 `E-700030` `credential` |
| `deletePlatformPasskey` | 403 `E-700029`. 404 `E-700028`. 409 `E-700027` |
| `startPlatformGoogleSignIn` | 404 `E-100002` while Google is not set up on the server |
| `confirmPlatformGoogleSignIn` | 404 `E-100002` while Google is not set up on the server. 401 `E-700026`. 401 `E-700001`. 503 `E-700032` |

After `E-700001` a passkey needs a new `startPlatformPasskeySignIn`, and Google a new start, because the challenge and the Google answer are used up. `completePlatformSignIn` answers `E-700026` too while the pending sign-in has no first step. `completePlatformPasskeySignIn` without an open challenge answers `E-700001` while the pending sign-in is live, so the first step is not lost.

### Bodies and results

| Schema | Fields |
|---|---|
| `PlatformPasskeyRequest` | `publicKey` (object, required): `PublicKeyCredentialRequestOptionsJSON` of WebAuthn |
| `PlatformPasskeySignIn` | `credential` (object, required): `AuthenticationResponseJSON` of WebAuthn |
| `PlatformPasskeyCreation` | `publicKey` (object, required): `PublicKeyCredentialCreationOptionsJSON` of WebAuthn |
| `PlatformPasskeyCreate` | `id` (uuid, required, client-made). `name` (string, required, 1 to 60 characters, no blank at either end and no control character). `credential` (object, required): `RegistrationResponseJSON` of WebAuthn |
| `PlatformPasskey` | `id` (uuid), `name` (string) and `createdAt` (date-time), all required and read-only |
| `PlatformGoogleRequest` | `authorizationUrl` (string, uri, required): where the console sends the browser |
| `PlatformGoogleSignInConfirm` | `code` and `state` (strings, required), as Google gave them to the page |

Changes to schemas that exist:

| Schema | Change | Part |
|---|---|---|
| `PlatformSignInStep` | `hasPasskey` says whether the person has a passkey. | 2 |
| `PlatformSetup` | New `passkey` (`PlatformPasskeyCreation`, required). | 2 |
| `PlatformSetupResult` | `recoveryCodes` has 10 items after `code`, and is empty after `passkey`. | 2 |
| `PlatformSetupComplete` | New optional `passkey` (`PlatformPasskeyCreate`), and `code` becomes optional. Exactly one of the two is sent, else `invalid_body` on `_root`. `password` goes only with `code`. | 2 |
| `PlatformStaff` | New `hasAuthenticator` (boolean) and `passkeyCount` (integer, minimum 0), required and read-only. | 2 |
| `PlatformStaff` | New `hasGoogle` (boolean), required and read-only: a Google account is bound. | 3 |
| `PlatformSession` | The same three fields for the person who is signed in: `hasAuthenticator` and `passkeyCount` with part 2, `hasGoogle` with part 3. The console needs them for its warning (part 4). | 2 and 3 |
| `PlatformSetupComplete`, `PlatformSessionCreate` | `password` goes from the first. The second goes, with `createPlatformSession`. | 4 |

### Lock and rate limits

- From part 4 on `completePlatformSignIn` is the only place where a guess can succeed, and the rules of the lock move to it from `createPlatformSession`.
- A passkey signs in during a lock too, because the lock is there against guessing and a signature cannot be guessed. It leaves the lock and the count as they are.
- Somebody who holds the Google account of a person can lock the authenticator app of that person, as somebody who reads the mailbox can today ("Email code").
- Every operation above whose security is not `platformSession` shares the budget of 60 requests in 10 minutes for one client address ("Operations").

### Passkeys

Facts are from [WebAuthn Level 3](https://www.w3.org/TR/webauthn-3/), checked on 25 December 2026.

- **Relying party.** The id is the host of `LUMIO_CONSOLE_ORIGIN`, so `console.lumiopos.com` and not `lumiopos.com`: no other site of the domain can ask for these passkeys. The origin must be equal to `LUMIO_CONSOLE_ORIGIN`, and an answer made in a frame of another site is refused. A passkey is bound to this id for good. When the host of the console changes, every passkey is lost but would still count as access, so whoever changes the host also deletes all passkeys. The part that builds passkeys adds the statement to `docs/runbook.md`.
- **Local development.** `LUMIO_CONSOLE_ORIGIN=http://localhost:<port>` gives the id `localhost`, the one host that browsers allow without `https`. An IP address such as `127.0.0.1` does not work. A passkey made there works only there.
- **User verification** is `required` in both ceremonies, and the server refuses an answer without the flag for it. So the device asks for its PIN, fingerprint or face each time, and a found laptop is not enough. This is what makes a passkey two factors in one step.
- **Discoverable.** `residentKey` is `required`, and the sign-in sends an empty `allowCredentials`. The person types no email, and the answer of `startPlatformPasskeySignIn` says nothing about anybody. The user handle is the `staffId`. The passkey gives the person, and the handle must agree with it.
- **Challenge.** 32 random bytes made by the server, used once. A new start replaces it. For a sign-in it is kept in the pending sign-in and ends with it, for a new passkey with the session and ends after 10 minutes, and for a set-up with the link and ends with it. The browser gets a `timeout` of 5 minutes, or of the time that is left when that is less.
- **Algorithms.** `pubKeyCredParams` offers ES256 (-7) and RS256 (-257), which some Windows computers need, and the API refuses a key of any other.
- **What the crate leaves to the API.** Checked in the source of `webauthn-rs` 0.6.3 on 26 December 2026. Its options for a new passkey say `residentKey` `discouraged` and offer ES384 too, so the API writes `residentKey`, `requireResidentKey` and `pubKeyCredParams` itself and checks the algorithm of the finished key. It looks at `crossOrigin` only for a new passkey, so the API refuses `crossOrigin` `true` at the sign-in itself. For a counter that did not rise it gives an error without the value. That error comes after the check of the signature, so the API then reads the value from `authenticatorData`. It writes `ERROR` lines about answers that anybody can send, some with bytes of the client in them, and an `ERROR` line raises an alert. So the log leaves out every event of the crates `webauthn_rs*`, whatever `RUST_LOG` says, and the API writes fixed lines of its own. Each of these has a test.
- **Backup flag.** A device says when the passkey is made whether it can be synced, and [the standard](https://www.w3.org/TR/webauthn-3/#sctn-authenticator-data) says that this never changes. The crate refuses a sign-in where it did. The answer is `E-700001`, and a `WARN` line has the `staff_id`, so that somebody can see why. The person uses another way in, or gets a new set-up link when there is none.
- **Attestation** is `none`. The API does not judge the make of a device.
- **Signature counter.** The API stores it, and looks at it only after the challenge, the origin, the user verification and the signature are right. A failure before that writes no entry. When the stored or the new value is not zero and the new one is not higher, a copy of the key may exist, and it may be the one that is ahead. So the API refuses the sign-in with `E-700001`, and in one transaction deletes every passkey of the person, because the holder of a copy may have added one, ends every session and writes the entry with the factor `passkey`. The comparison and the new value use the row as it is under the lock of the staff row, so two sign-ins at a time cannot both pass. Without an authenticator app the person then has no access and needs a new set-up link, and the only Owner needs `owner-link`. One case ends nothing and only gets `E-700001`: the counter is lower than the stored one, and the challenge was made before the last accepted sign-in with this passkey. That is a request that was slow on its way. It writes the same entry with `endedPasskeys` 0 and no `ERROR` line. For it the API stores when a challenge was made and when a passkey last signed in. An equal counter that is not zero is never taken for such a request but always for a copy, because one key does not give such a value twice. With a counter that rose, or that is always zero, an older challenge signs in as usual. For a copy, the entry has the number of deleted passkeys in `endedPasskeys`, and an `ERROR` line raises an alert. Many passkeys always send zero, and for them the counter says nothing.
- **Several.** A person has at most 10, and the console advises two on different devices. Each has a name that the person types when they make it. There is no rename: the person removes it and makes another. The options list the passkeys that exist, so one device is not registered twice.
- **Repeats.** `createPlatformPasskey` looks the `id` up first. The same person and body answer 200 with the stored passkey, anything else is `id_conflict`, and only an unknown `id` goes on to the limit of 10 and the credential. All of it runs under the lock of the staff row, after a second look in that transaction that the session is still live. So a set-up link that was made meanwhile leaves no passkey behind, and two at a time cannot pass the limit.
- **Adding** needs a session that started at most 10 minutes ago, else `E-700029`, and the console asks the person to sign in again. Otherwise somebody at an unattended computer could add a passkey of their own to the account and keep it. Of the two calls only `startPlatformPasskeyCreation` checks this. Its challenge carries the proof to `createPlatformPasskey`, which answers `E-700030` when no challenge is live. The rule only stops that new passkey: at the computer of an Owner the same person can still use every right of the Owner, such as inviting somebody.
- **Removing** needs a fresh session too, else `E-700029`. Otherwise somebody at a stolen computer could remove the other passkey and shut the person out. It ends every other session of the person, because the lost device may hold one. It works under the lock of the staff row and looks there again that its own session is live, else 401 `E-110006`, so a session that a removal has just ended removes nothing. Two removals at a time cannot take the last two factors. The person removes only their own. For a colleague an Owner sends a set-up link or removes the account.
- **The last factor.** `deletePlatformPasskey` answers `E-700027` when the person has no authenticator app and no other passkey. No operation removes an authenticator app but a new set-up link. A person who set up a passkey only and wants an authenticator app gets a new link too.

### Google

Facts are from [Google, OpenID Connect](https://developers.google.com/identity/openid-connect/openid-connect), [Google, verify the ID token](https://developers.google.com/identity/gsi/web/guides/verify-google-id-token), [OpenID Connect Core](https://openid.net/specs/openid-connect-core-1_0.html) and [RFC 9700](https://www.rfc-editor.org/rfc/rfc9700), checked on 25 December 2026.

- **Flow.** The authorization code flow with a redirect of the whole page. No script of Google runs in the console. `authorizationUrl` asks for the scope `openid email` with `prompt=select_account`.
- **The way back.** Google sends the browser to `<console origin>/sign-in/google`, a page of the console and not a path of the API. A request that comes from Google is cross-site: the browser leaves out a `SameSite=Strict` cookie, and the origin check refuses it. The page reads `code` and `state`, removes them from its address and calls `confirmPlatformGoogleSignIn`. That call is same-origin, so neither rule needs an exception. When Google sends `error` and no `code`, the page calls nothing and shows a text of its own, never one from the address, because anybody can make a link to this page.
- **State, nonce and PKCE.** `startPlatformGoogleSignIn` makes the three at random and keeps them in the pending sign-in. PKCE uses `S256`. A `state` that is not the one in the row, or a cookie that names no Google start, answers `E-700026`: no code goes to Google and the row stays as it is, so a link from a stranger does not end a sign-in that is under way. A `code` that was put in from another browser fails on the verifier and on the nonce.
- **The code** can be in the log of a proxy, because it is in the address of the page. It is worth nothing there: it works once, and only with the client secret and the verifier.
- **ID token.** The API gets it straight from `https://oauth2.googleapis.com/token` over TLS and never from the browser. OpenID Connect Core, 3.1.3.7, allows that instead of a check of the signature, so the API fetches no keys. It checks that `iss` is `https://accounts.google.com` or `accounts.google.com`, `aud` is exactly the client id, `azp` is the client id when present, `exp` is not past, and `nonce` is the one of this sign-in. It keeps no token.
- **The first use.** With no account bound, `email_verified` must be true, and `email`, in lowercase, must be the address of a person with access and no bound account. Google must also be the authority for the address: it ends with `@gmail.com`, or `hd` is there. For any other address Google says that the owner may have changed since.
- **Binding.** The first complete sign-in that began with Google binds the `sub` of the account to the person, in the same transaction. The second step has then proved that both belong to one person. Nothing is bound by a sign-in that stops after the first step, or whose second step is a passkey of somebody else. Under the lock of the staff row the API looks again: the person has no bound account or this one, and nobody else has this `sub`. Otherwise it answers `E-700001` and starts no session.
- **After that** only the `sub` counts. An address that changes at Google changes nothing here, not even the address in the console, where the email codes go. Another Google account with the same address is refused with `E-700001`. A `sub` belongs to one person at most. A new set-up link ends the binding, and that is the way to use another account.
- **No answer.** The call to Google runs with no transaction and no lock open. `E-700032` is for no answer within 5 seconds, a 5xx, and an error about our settings, such as `invalid_client`, `unauthorized_client` or `redirect_uri_mismatch`, which also writes an `ERROR` line. An empty `code`, or one over 2,048 characters, is `invalid_body` and goes nowhere. The person starts again or uses another way.
- **Refused.** `E-700001` is for every other error of Google, such as `invalid_grant` or `invalid_request`, because it can come from the `code` that the caller sent, and it raises nothing. It is also for every check of the ID token that fails, and for an account that the rules of the first use or of the binding do not let in.
- **Settings.** `LUMIO_CONSOLE_GOOGLE_CLIENT_ID` and `LUMIO_CONSOLE_GOOGLE_CLIENT_SECRET` in `api.env`, both or none. The secret is never logged. The redirect address comes from `LUMIO_CONSOLE_ORIGIN` and is registered at Google exactly. Without the two settings only the two Google operations are off. With one of them, or with a value that cannot be right, the same two are off and the startup of the API writes an `ERROR` line. The rest of the console stays on, unlike with a mistake in the other settings of the console, because Google is only one of the ways in. The console shows the button from the release on that follows the settings.

### Apple

Not in this draft. Its part starts with a contract of its own, because two facts do not fit the flow of Google ([Apple, request an authorization](https://developer.apple.com/documentation/signinwithapplerestapi/request-an-authorization-to-the-sign-in-with-apple-server.), checked on 25 December 2026):

- When the email is asked for, Apple answers only with a form that the browser posts from Apple. That is a cross-site POST, which the origin check refuses and a static page cannot read.
- The return address cannot be `localhost` or an IP address, so it cannot be tried on a computer of a developer.

### Set-up link without a password

- The rules of "Set-up link" stay. The page of the console asks for no password. From part 2 on the person chooses the app or a passkey, and can add passkeys afterwards.
- `completePlatformSetup` checks the token, then `password` when it is there, then `code` or `passkey`. An `id` in `passkey` that any passkey has is 409 `id_conflict`, before the credential is read, and the link and its challenge stay. There is no 200 for a repeat: the link is used up, so it answers `E-700002` as today. A passkey that cannot be checked is `E-700030` on `passkey`. The link stays, but its challenge is used up, so the page calls `startPlatformSetup` again.
- An authenticator app comes with ten recovery codes, a passkey with none.
- A new link also ends all passkeys and the bound Google account, and the password while its column exists.

### When email does not arrive

- A passkey needs no email, and neither does Google. The console offers them on its first page and says, after a code was asked for, to look in the spam folder and that the code of the last minutes still works.
- With an authenticator app alone there is no way in while email is down, because the email code is the first step. So every Owner should have a passkey (from part 2 on), and there should be two Owners.
- The only Owner always gets back in with `lumio-admin owner-link` on the server. It prints the link, sends no email, and the finished set-up starts a session. This needs SSH to the server and nothing else.
- Anybody else without a passkey or Google waits. An Owner cannot hand out a link, because it is in no response.

### Log, colleagues and restore

| Action | Written by | `details` | Part |
|---|---|---|---|
| `staff.sign_in` | also `completePlatformPasskeySignIn` | `factor` can be `passkey`, and `firstStep` can be `google`. With a passkey it is `email` or `google` when the pending first step is of the same person, else `null` | 2 and 3 |
| `staff.sign_in_failed`, listed only for the Owner role | also `completePlatformPasskeySignIn` for the counter | `factor` can be `passkey`, `firstStep` as above, and with `passkey` also `endedPasskeys` | 2 and 3 |
| `staff.set_up` | `completePlatformSetup` | `factor` can be `passkey` | 2 |
| `staff.create_passkey` | `createPlatformPasskey` | `clientAddress`, `passkeyId` | 2 |
| `staff.delete_passkey` | `deletePlatformPasskey` | `clientAddress`, `passkeyId` | 2 |
| `staff.link_google` | the sign-in that binds the account | `clientAddress` | 3 |

- An unknown passkey and a refused Google account write no entry. Anybody can cause them, and none of them says that somebody holds a factor of a person. A code for a person without an authenticator app writes none either.
- An entry `staff.sign_in_failed` with the factor `passkey` means a counter that did not rise.
- The answer to the lock alert in `docs/runbook.md`, "Alerts", tells the person to secure the mailbox first. Part 3 adds the Google account to it.
- In `PlatformStaff` an Owner sees of a colleague which kinds of factor exist (`hasAuthenticator`, `passkeyCount`, `hasGoogle`). The names of the passkeys, the address of the Google account and the time of the last sign-in are not there. A role with `audit.view` sees there which factor somebody used, as today, and when a passkey or a Google account came or went, but never the name of a passkey.
- `db/after_restore.sql` then ends passkeys and bound Google accounts too. A restored database can hold a passkey that its owner removed because the device was lost. It also works on a database from before these tables.
- `LUMIO_CONSOLE_KEY` protects the authenticator apps, the recovery codes and the email codes. A new key by itself ends no passkey and no bound Google account, and an authenticator app that no code can match would still count as access. The key is changed only when it leaked, and whoever had it may have added a passkey of their own. So the change of the key ends every way in for everybody, as `db/after_restore.sql` does, and each person gets a new set-up link. The part that builds passkeys corrects the row of the key in `docs/runbook.md`, "Rotating secrets", and adds the statements for this there.

### What is built in which part

Each part can be released alone, except that part 1, which is built, goes out together with part 2: with part 1 alone, a person who was set up without a password has only the way by email, and a stranger can close it. The console of today works until its new pages are there. The API is released before the console pages that need it. A part that adds an `ERROR` line also adds its first step to `docs/runbook.md`, "Alerts".

1. **Email code with the authenticator app.** Built. `createPlatformSession` still takes email, password and code, so the console of today works. The console first shows the new pages beside the page with the password, and drops that page as part 4 says.
2. **Passkeys.** The operations of part 2, the choice in the set-up, the factors in `PlatformStaff`.
3. **Google.** The two operations and two settings.
4. **The password goes.** `createPlatformSession` and `password` of the set-up are removed, and `E-700001` no longer names a password. The console drops its page with the password only when the check below has passed for everybody, part 2 is released and everybody with access has a passkey or a bound Google account, because a stranger can keep the way by email closed. From then on the set-up page and the console warn a person who has neither that they can be shut out. Part 4 comes with the first release after that, so the way in with a password does not stay open. It empties every stored password.
5. **Apple**, after a contract of its own.

The people who have access today keep the authenticator app and the recovery codes, and need no new link. The address of a person who came in with `owner-link` was never proved to get email. So this check comes before the console drops the page with the password:

- Everybody with access signs in once with an email code, while the page with the password is still there. An Owner filters the log by `staff.sign_in` and by person, and looks for a `firstStep` that is `email`. An entry with `null`, `google` or `password`, or from before part 1, does not count.
- When no email arrives because the address is wrong, the person needs a new account, because an address never changes: an Owner invites the right address and removes the old account. The only Owner runs `owner-link` with the right address first.

A rollback keeps the schema, so each release must run on the schema of the next one ("Rollback" in `docs/runbook.md`):

- Part 1 lets a person have an authenticator app without a password. A password without the app stays impossible until part 4, because the release before reads both together. That release does not let in a person without a password and shows them without access. The people of today still sign in there. It also needs `password` in `completePlatformSetup`, so the console goes back together with the API. Otherwise nobody could finish a set-up.
- Part 2 lets a person have a passkey only. The release before shows such a person without access.
- A release that does not know passkeys must still end them with a new set-up link. So the database itself deletes the passkeys, the bound Google account, the email codes and the pending sign-ins when a set-up link is made. After a rollback, a restore uses the `after_restore.sql` of the newer release.
- The password column is dropped in the release after part 4, not in part 4. The release before part 4 still reads the column. In the release of part 4 the API and `lumio-admin` neither read nor write it. Part 4 also drops the check that forbids a password without the app, and until the column is dropped the database clears the password when a set-up link is made. `after_restore.sql` clears the password as long as the column exists, because a restored database can be from before part 4 and still have the check.

## Open questions

- The legal view on keeping the log for 3 years (PRD, section 9) is an input of the owner (`../open-questions.md`, "Inputs only the owner has"). The build does not wait for it, the launch does.
